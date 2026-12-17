//! Picking what a screenshot shows: the screen stands still and dark, and
//! the part under the pointer (a window, or the area dragged) is bright.

use std::sync::Once;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, HWND_TOPMOST, IDC_CROSS, LoadCursorW,
    PostMessageW, RegisterClassExW, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, WA_INACTIVE, WM_ACTIVATE, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP, WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, Result, w};

use super::capture::{Shot, windows as open_windows};
use crate::config::{Backdrop, Rgba, Theme};
use crate::events::WM_APP_PICKER;
use crate::layout::{RectF, RectI};
use crate::monitors::{self, MonitorInfo};
use crate::render::device::RenderDevice;
use crate::render::image::upload_pbgra;
use crate::render::island::IslandVisual;
use crate::ui::painter::{Align, TextCache, TextStyle, draw_on};

const CLASS: PCWSTR = w!("PixelPerchPicker");
const HINT: &str = k!("Drag over an area, or click a window  ·  Enter takes everything  ·  Esc");

/// Less movement than this (px) is a click, not an area.
const CLICK: i32 = 4;
const SHADE: Rgba = Rgba(0, 0, 0, 0x73);
const PILL: Rgba = Rgba(0x1C, 0x1C, 0x1E, 0xE6);
const WHITE: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0xFF);
/// Sizes in DIP.
const LINE: f32 = 1.5;
const PILL_H: f32 = 32.0;
const LABEL_H: f32 = 24.0;

/// What the picker's window tells the island's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Signal {
    Move = 1,
    Down,
    Up,
    Everything,
    Cancel,
}

impl Signal {
    pub fn from_id(id: usize) -> Option<Signal> {
        [Signal::Move, Signal::Down, Signal::Up, Signal::Everything, Signal::Cancel].into_iter().find(|s| *s as usize == id)
    }
}

/// How picking ended.
pub enum Picked {
    Nothing,
    Part(Shot),
}

/// What would be taken with the pointer at `at`, pressed at `from`.
fn part(from: Option<(i32, i32)>, at: (i32, i32), windows: &[RectI], screens: &[RectI], all: RectI) -> RectI {
    if let Some(f) = from.filter(|f| (f.0 - at.0).abs() >= CLICK || (f.1 - at.1).abs() >= CLICK) {
        // Both ends are in it: the last row and column can be reached.
        return RectI { left: f.0.min(at.0), top: f.1.min(at.1), right: f.0.max(at.0) + 1, bottom: f.1.max(at.1) + 1 };
    }
    windows.iter().chain(screens).find(|r| r.contains(at.0, at.1)).copied().unwrap_or(all)
}

fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let signal = match msg {
        WM_MOUSEMOVE => Some(Signal::Move),
        WM_LBUTTONDOWN => Some(Signal::Down),
        WM_LBUTTONUP => Some(Signal::Up),
        WM_RBUTTONUP => Some(Signal::Cancel),
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => Some(Signal::Cancel),
        WM_KEYDOWN if wp.0 as u16 == VK_RETURN.0 => Some(Signal::Everything),
        // Another window came to the front.
        WM_ACTIVATE if wp.0 as u32 & 0xFFFF == WA_INACTIVE => Some(Signal::Cancel),
        _ => None,
    };
    unsafe {
        let Some(s) = signal else { return DefWindowProcW(hwnd, msg, wp, lp) };
        let island = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if island != 0 {
            let _ = PostMessageW(Some(HWND(island as *mut _)), WM_APP_PICKER, WPARAM(s as usize), lp);
        }
    }
    LRESULT(0)
}

pub struct Picker {
    hwnd: HWND,
    visual: IslandVisual,
    shot: Shot,
    picture: ID2D1Bitmap1,
    windows: Vec<RectI>,
    screens: Vec<MonitorInfo>,
    from: Option<(i32, i32)>,
    at: (i32, i32),
    /// What is bright now, and whether an area is being dragged.
    shown: Option<(RectI, bool)>,
    /// The window that had the keyboard before.
    prev: HWND,
}

impl Picker {
    pub fn open(shot: Shot, island: HWND, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<Picker> {
        register_class();
        let all = shot.at;
        let windows = open_windows();
        let picture = upload_pbgra(dev, all.width() as u32, all.height() as u32, &shot.px)?;
        let (w, h) = (all.width(), all.height());
        unsafe {
            let mut pt = POINT::default();
            GetCursorPos(&mut pt)?;
            let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP;
            let instance = GetModuleHandleW(None)?.into();
            let hwnd = CreateWindowExW(ex, CLASS, w!("PixelPerch screenshot"), WS_POPUP, all.left, all.top, w, h, None, None, Some(instance), None)?;
            let visual = IslandVisual::new(dev, hwnd).inspect_err(|_| {
                let _ = DestroyWindow(hwnd);
            })?;
            let prev = GetForegroundWindow();
            // From here on dropping it destroys the window.
            let mut p =
                Picker { hwnd, visual, shot, picture, windows, screens: monitors::enumerate(), from: None, at: (pt.x, pt.y), shown: None, prev };
            let size = Vector2 { x: w as f32, y: h as f32 };
            p.visual.set_theme(&Theme { backdrop: Backdrop::Solid, tint: Rgba(0, 0, 0, 0xFF), ..theme.clone() })?;
            p.visual.resize_content(dev, size.x, size.y)?;
            p.visual.set_shape(size, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false)?;
            p.draw(dev, text, theme)?;
            SetWindowPos(hwnd, Some(HWND_TOPMOST), all.left, all.top, w, h, SWP_SHOWWINDOW)?;
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
            // Last: what happened while it opened doesn't count.
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, island.0 as isize);
            Ok(p)
        }
    }

    fn part(&self) -> RectI {
        let screens: Vec<RectI> = self.screens.iter().map(|m| m.rect).collect();
        part(self.from, self.at, &self.windows, &screens, self.shot.at)
    }

    /// `Some` once something (or nothing) was picked.
    pub fn on_signal(&mut self, s: Signal, lp: LPARAM, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Option<Picked> {
        let here = ((lp.0 & 0xFFFF) as i16 as i32 + self.shot.at.left, ((lp.0 >> 16) & 0xFFFF) as i16 as i32 + self.shot.at.top);
        match s {
            Signal::Cancel => return Some(Picked::Nothing),
            Signal::Everything => return self.take(self.shot.at),
            Signal::Down => (self.from, self.at) = (Some(here), here),
            // Pressed before the picker was there: not meant for it.
            Signal::Up if self.from.is_none() => {}
            Signal::Up => {
                self.at = here;
                return self.take(self.part());
            }
            Signal::Move => {
                // Where it is by now: moves that waited are skipped.
                let mut pt = POINT::default();
                if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                    self.at = (pt.x, pt.y);
                }
            }
        }
        if let Err(e) = self.draw(dev, text, theme) {
            crate::log::debug(&format!("picker redraw failed: {e}"));
        }
        None
    }

    fn take(&self, r: RectI) -> Option<Picked> {
        Some(self.shot.cut(r).map_or(Picked::Nothing, Picked::Part))
    }

    fn draw(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<()> {
        let part = self.part();
        let dragging = self.from.is_some();
        if self.shown == Some((part, dragging)) {
            return Ok(());
        }
        self.shown = Some((part, dragging));
        let all = self.shot.at;
        let screen = self.screens.iter().find(|m| m.rect.contains(self.at.0, self.at.1));
        let (s, sr) = screen.map_or((1.0, all), |m| (m.scale, m.rect));
        let local = |r: RectI| RectF { x: (r.left - all.left) as f32, y: (r.top - all.top) as f32, w: r.width() as f32, h: r.height() as f32 };
        let (full, bright, sr) = (local(all), local(part), local(sr));
        let picture = &self.picture;
        let st = TextStyle { size: 13.0 * s, weight: 600, color: WHITE, align: Align::Center, ..TextStyle::default() };
        // Drawn in px: the screens may differ in scale.
        draw_on(self.visual.content_surface(), &dev.dwrite, text, theme, 1.0, |p| {
            p.scaled_image(picture, full);
            p.round_rect(full, 0.0, SHADE);
            let line = (LINE * s).round().max(1.0);
            let edge = RectF { x: bright.x - line, y: bright.y - line, w: bright.w + 2.0 * line, h: bright.h + 2.0 * line };
            p.round_rect(edge, 0.0, theme.accent);
            p.push_clip(bright);
            p.scaled_image(picture, full);
            p.pop_clip();
            let size = format!("{} × {}", part.width(), part.height());
            let w = p.text_width(&size, &st) + 20.0 * s;
            let label = label_place(bright, (w, LABEL_H * s), 8.0 * s, sr);
            p.round_rect(label, label.h / 2.0, PILL);
            p.text(&size, label, &st);
            if !dragging {
                let w = p.text_width(crate::i18n::tr(HINT), &st) + 36.0 * s;
                let pill = RectF { x: sr.x + (sr.w - w) / 2.0, y: sr.y + sr.h * 0.82, w, h: PILL_H * s };
                p.round_rect(pill, pill.h / 2.0, PILL);
                p.text(crate::i18n::tr(HINT), pill, &st);
            }
        })
    }
}

/// Where the size goes: under the part's right end, or inside it when there
/// is no room below.
fn label_place(part: RectF, size: (f32, f32), gap: f32, screen: RectF) -> RectF {
    let below = part.y + part.h + gap;
    let y = if below + size.1 <= screen.y + screen.h { below } else { part.y + part.h - gap - size.1 };
    let x = (part.x + part.w - size.0).min(screen.x + screen.w - gap - size.0).max(screen.x + gap);
    RectF { x, y: y.max(screen.y), w: size.0, h: size.1 }
}

impl Drop for Picker {
    fn drop(&mut self) {
        unsafe {
            // Nothing it says from now on counts.
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            // The keyboard goes back, unless the user has moved on.
            if GetForegroundWindow() == self.hwnd && !self.prev.is_invalid() {
                let _ = SetForegroundWindow(self.prev);
            }
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn r(left: i32, top: i32, right: i32, bottom: i32) -> RectI {
        RectI { left, top, right, bottom }
    }
    const SCREEN: RectI = r(0, 0, 1920, 1080);

    #[test]
    fn a_click_takes_the_front_window_or_the_screen() {
        let windows = [r(100, 100, 500, 400), r(0, 0, 900, 900)];
        let at = |x, y| part(Some((x, y)), (x + 1, y), &windows, &[SCREEN], SCREEN);
        assert_eq!(at(200, 200), windows[0]);
        assert_eq!(at(50, 50), windows[1]);
        assert_eq!(at(1500, 50), SCREEN);
    }

    #[test]
    fn a_drag_takes_the_area_in_any_direction() {
        let drag = |a, b| part(Some(a), b, &[SCREEN], &[SCREEN], SCREEN);
        assert_eq!(drag((10, 20), (110, 70)), r(10, 20, 111, 71));
        assert_eq!(drag((110, 70), (10, 20)), r(10, 20, 111, 71));
        // To the very last pixel.
        assert_eq!(drag((0, 0), (1919, 1079)), SCREEN);
    }

    #[test]
    fn the_size_stays_on_the_screen() {
        let screen = RectF { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };
        let l = label_place(RectF { x: 10.0, y: 10.0, w: 300.0, h: 200.0 }, (80.0, 24.0), 8.0, screen);
        assert_eq!((l.x, l.y), (230.0, 218.0));
        let l = label_place(screen, (80.0, 24.0), 8.0, screen);
        assert!(l.y + l.h <= 1080.0 && l.x + l.w <= 1920.0);
        let tiny = label_place(RectF { x: 0.0, y: 0.0, w: 5.0, h: 5.0 }, (80.0, 24.0), 8.0, screen);
        assert!(tiny.x >= 0.0);
    }

    #[test]
    fn signals_come_back_from_their_numbers() {
        assert_eq!(Signal::from_id(Signal::Up as usize), Some(Signal::Up));
        assert_eq!(Signal::from_id(0), None);
    }
}
