//! Native-first taskbar. Explorer owns every button, input, layout, pin and
//! flyout. The optional rail is a non-activating, click-through decoration.
//! No polling, appbar reservation, icon enumeration, DComp device or shell injection.
use std::{cell::{Cell, RefCell}, sync::Once};
use windows::core::w;
use windows::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{BeginPaint, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, EndPaint,
        FillRect, FrameRgn, GetMonitorInfoW, InvalidateRect, MonitorFromWindow, MONITOR_DEFAULTTONEAREST,
        MONITORINFO, PAINTSTRUCT, SetWindowRgn},
    System::LibraryLoader::GetModuleHandleW,
    UI::{Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        HiDpi::GetDpiForWindow,
        WindowsAndMessaging::*},
};
use crate::{config::{BarMonitors, TaskbarCfg, Theme}, events::WM_APP_NATIVE_TASKBAR};
use super::explorer;

thread_local! {
    static STYLE: RefCell<Style> = RefCell::new(Style::default());
    static WATCHED: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    static TARGET: Cell<HWND> = Cell::new(HWND::default());
    static POSTED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Bounds { x: i32, y: i32, w: i32, h: i32 }

/// Only place the accent within a fully shown taskbar. Coordinates can be
/// negative on secondary screens. No art is shown on the auto-hide sliver.
fn rail(r: RECT, m: RECT, dpi: u32, width: f32) -> Option<Bounds> {
    let (w, h) = (r.right-r.left, r.bottom-r.top);
    let inset = ((dpi.max(96) as f32/96.0)*2.0).round() as i32;
    if w < 16 || h < 16 || r.left < m.left-1 || r.top < m.top-1 ||
        r.right > m.right+1 || r.bottom > m.bottom+1 { return None; }
    if w >= h && w >= (m.right-m.left)/2 {
        let len = (w as f32 * width.clamp(20.0, 70.0)/100.0).round() as i32;
        let y = if (r.bottom-m.bottom).abs() <= 1 { r.top+inset }
                else if (r.top-m.top).abs() <= 1 { r.top+inset }
                else { return None };
        Some(Bounds { x: r.left+(w-len)/2, y, w: len, h: h-2*inset })
    } else if h > w && h >= (m.bottom-m.top)/2 {
        let len = (h as f32 * width.clamp(20.0, 70.0)/100.0).round() as i32;
        let x = if (r.right-m.right).abs() <= 1 { r.left+inset }
                else if (r.left-m.left).abs() <= 1 { r.left+inset }
                else { return None };
        Some(Bounds { x, y: r.top+(h-len)/2, w: w-2*inset, h: len })
    } else { None }
}

struct Decoration {
    hwnd: HWND,
    // Only repaint or reposition when the actual appearance changes.
    last: Option<(Bounds, u32, u8)>,
}
impl Drop for Decoration {
    fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.hwnd); } }
}
impl Decoration {
    fn new() -> Option<Self> {
        register();
        unsafe {
            let h = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                w!("HwinilandNativeTaskbarRail"), w!(""), WS_POPUP,
                0, 0, 1, 1, None, None, Some(GetModuleHandleW(None).ok()?.into()), None
            ).ok()?;
            Some(Self { hwnd: h, last: None })
        }
    }

    fn hide(&mut self) {
        if self.last.take().is_some() { unsafe { let _ = ShowWindow(self.hwnd, SW_HIDE); } }
    }

    fn show(&mut self, b: Bounds, colour: u32, alpha: u8) {
        if self.last == Some((b, colour, alpha)) { return; }
        unsafe {
            let old = self.last;
            if old.map(|(v, _, _)| (v.w, v.h)) != Some((b.w,b.h)) {
                let d = b.w.min(b.h).min(24);
                let region = CreateRoundRectRgn(0, 0, b.w+1, b.h+1, d, d);
                if region.is_invalid() { self.hide(); return; }
                if SetWindowRgn(self.hwnd, Some(region), true) == 0 {
                    let _ = DeleteObject(region.into());
                    self.hide(); return;
                }
            }
            if old.map(|(_,c,_)|c) != Some(colour) || old.map(|(v,_,_)| (v.w,v.h)) != Some((b.w,b.h)) {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, colour as isize);
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
            if old.map(|(_,_,a)|a) != Some(alpha) &&
                SetLayeredWindowAttributes(self.hwnd, COLORREF(0x00FF00FF), alpha, LWA_ALPHA | LWA_COLORKEY).is_err() {
                self.hide(); return;
            }
            if old.map(|(v,_,_)|v) != Some(b) &&
                SetWindowPos(self.hwnd, Some(HWND_TOPMOST), b.x,b.y,b.w,b.h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW).is_err() {
                self.hide(); return;
            }
            self.last = Some((b, colour, alpha));
        }
    }
}
fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let c = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            hInstance: instance.into(), lpfnWndProc: Some(wndproc),
            lpszClassName: w!("HwinilandNativeTaskbarRail"),
            ..Default::default()
        };
        RegisterClassExW(&c);
    });
}
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            // Transparent interior: never cover Explorer's icons or input.
            let key = CreateSolidBrush(COLORREF(0x00FF00FF));
            if !key.is_invalid() {
                let _ = FillRect(dc, &ps.rcPaint, key);
                let _ = DeleteObject(key.into());
            }
            let mut r = RECT::default();
            if GetClientRect(hwnd, &mut r).is_ok() {
                let d = (r.right-r.left).min(r.bottom-r.top).min(24);
                let region = CreateRoundRectRgn(0, 0, r.right+1, r.bottom+1, d, d);
                let c = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as u32;
                let b = CreateSolidBrush(COLORREF(if c == 0x00FF00FF { 0x00FE00FF } else { c }));
                if !region.is_invalid() && !b.is_invalid() {
                    let _ = FrameRgn(dc, region, b, 2, 2);
                }
                if !b.is_invalid() { let _ = DeleteObject(b.into()); }
                if !region.is_invalid() { let _ = DeleteObject(region.into()); }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        },
        _ => unsafe { DefWindowProcW(hwnd,msg,wp,lp) },
    }
}

struct Hook(HWINEVENTHOOK);
impl Drop for Hook {
    fn drop(&mut self) { unsafe { let _ = UnhookWinEvent(self.0); } }
}

unsafe extern "system" fn on_shell_event(_: HWINEVENTHOOK, event: u32, hwnd: HWND,
    object: i32, child: i32, _: u32, _: u32)
{
    if !matches!(event, EVENT_OBJECT_DESTROY | EVENT_OBJECT_SHOW | EVENT_OBJECT_HIDE | EVENT_OBJECT_LOCATIONCHANGE)
        || object != OBJID_WINDOW.0 || child != 0 { return; }
    if !WATCHED.with(|w| w.borrow().contains(&hwnd)) { return; }
    TARGET.with(|t| {
        if !t.get().is_invalid() && !POSTED.replace(true) {
            if unsafe { PostMessageW(Some(t.get()),WM_APP_NATIVE_TASKBAR,WPARAM(0),LPARAM(0)) }.is_err() {
                POSTED.set(false);
            }
        }
    });
}

#[derive(Default)]
struct Style {
    enabled: bool,
    monitors: BarMonitors,
    width: f32,
    opacity: f32,
    colour: u32,
    game: bool,
    fullscreen: bool,
    paused: bool,
    hooks: Vec<Hook>,
    bars: Vec<(HWND, Option<Decoration>)>,
}

impl Style {
    fn clear_shell(&mut self) {
        WATCHED.with_borrow_mut(Vec::clear);
        self.hooks.clear();
        self.bars.clear();
    }
    fn rebuild(&mut self) {
        self.clear_shell();
        if !self.enabled { return; }
        let Some(main) = explorer::explorer_main_tray() else { return; };
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(main, Some(&mut pid)); }
        if pid == 0 { return; }
        let handles = if self.monitors == BarMonitors::Primary { vec![main] }
            else { explorer::explorer_trays().into_iter().filter(|h| {
                let mut p = 0;
                unsafe { GetWindowThreadProcessId(*h,Some(&mut p)); }
                p == pid
            }).collect() };
        WATCHED.with_borrow_mut(|w| *w = handles.clone());
        // Only watch shell visibility/lifetime and geometry, not focus,
        // accessibility names, selection or unrelated Explorer activity.
        for (first, last) in [(EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE)] {
            let hook = unsafe { SetWinEventHook(first, last,
                None, Some(on_shell_event), pid, 0, WINEVENT_OUTOFCONTEXT) };
            // Do not display an ornament when we cannot reliably track auto-hide.
            if hook.is_invalid() { self.clear_shell(); return; }
            self.hooks.push(Hook(hook));
        }
        self.bars = handles.into_iter().map(|h|(h,None)).collect();
        self.refresh();
    }
    fn refresh(&mut self) {
        if !self.enabled { return; }
        let blocked = self.game || self.fullscreen || self.paused || self.opacity <= 0.0;
        let alpha = (self.opacity.clamp(0.0,100.0)*2.55).round() as u8;
        for (shell, decoration) in &mut self.bars {
            let b = if blocked { None } else { unsafe {
                let mut r = RECT::default();
                let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                if !IsWindowVisible(*shell).as_bool() || GetWindowRect(*shell,&mut r).is_err() ||
                    !GetMonitorInfoW(MonitorFromWindow(*shell,MONITOR_DEFAULTTONEAREST),&mut m).as_bool() {
                    None
                } else { rail(r,m.rcMonitor,GetDpiForWindow(*shell),self.width) }
            }};
            match b {
                Some(b) => {
                    if decoration.is_none() { *decoration = Decoration::new(); }
                    if let Some(d) = decoration { d.show(b,self.colour,alpha); }
                }
                None => { if let Some(d) = decoration { d.hide(); } }
            }
        }
    }
}

fn colour(theme: &Theme) -> u32 {
    let c = theme.accent;
    u32::from(c.0) | (u32::from(c.1)<<8) | (u32::from(c.2)<<16)
}
pub fn sync(cfg: &TaskbarCfg, theme: &Theme, owner: HWND) {
    TARGET.set(owner);
    STYLE.with_borrow_mut(|s| {
        let rebuild = s.enabled != cfg.enabled || s.monitors != cfg.monitors ||
            (cfg.enabled && s.hooks.is_empty());
        s.enabled = cfg.enabled;
        s.monitors = cfg.monitors;
        s.width = cfg.native_width;
        s.opacity = cfg.native_opacity;
        s.colour = colour(theme);
        s.fullscreen = cfg.enabled && crate::monitors::game_mode_active();
        if rebuild { s.rebuild(); } else { s.refresh(); }
    });
}
pub fn theme(theme: &Theme) {
    STYLE.with_borrow_mut(|s| {
        let c = colour(theme);
        if c != s.colour { s.colour = c; s.refresh(); }
    });
}
pub fn foreground() {
    STYLE.with_borrow_mut(|s| {
        if !s.enabled { return; }
        s.fullscreen = crate::monitors::game_mode_active();
        s.refresh();
    });
}
pub fn game(locked: bool) {
    STYLE.with_borrow_mut(|s| { if s.game != locked { s.game = locked; s.refresh(); } });
}
pub fn pause(paused: bool) {
    STYLE.with_borrow_mut(|s| { if s.paused != paused { s.paused = paused; s.refresh(); } });
}
pub fn shell_changed() { STYLE.with_borrow_mut(Style::rebuild); }
/// A work-area or colour broadcast is not a shell restart; avoid reallocating windows/hooks.
pub fn settings_changed() { STYLE.with(|s| { if let Ok(mut s) = s.try_borrow_mut() { s.refresh(); } }); }
pub fn on_message() { POSTED.set(false); STYLE.with_borrow_mut(Style::refresh); }
pub fn shutdown() {
    TARGET.set(HWND::default()); POSTED.set(false);
    STYLE.with_borrow_mut(|s| { s.enabled = false; s.clear_shell(); });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rect(left:i32,top:i32,right:i32,bottom:i32)->RECT { RECT { left,top,right,bottom } }
    #[test]
    fn centered_bottom_rail() {
        assert_eq!(rail(rect(0,1040,1920,1080),rect(0,0,1920,1080),96,40.0),
            Some(Bounds{x:576,y:1042,w:768,h:36}));
    }
    #[test]
    fn hidden_shell_has_no_rail() {
        assert!(rail(rect(0,1078,1920,1118),rect(0,0,1920,1080),96,40.0).is_none());
    }
    #[test]
    fn side_bar_on_negative_monitor() {
        assert_eq!(rail(rect(-1280,0,-1232,720),rect(-1280,0,0,720),144,50.0),
            Some(Bounds{x:-1238,y:180,w:42,h:360}));
    }
}
