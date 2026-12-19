//! Native-first taskbar. Explorer owns every button, input, layout, pin and
//! flyout. The optional rail is a non-activating, click-through decoration.
//! Reuse the island device to draw the glass without replacing the shell.
pub(crate) mod region;
use std::{cell::{Cell, RefCell}, sync::Once};
use windows::core::w;
use windows::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITOR_DEFAULTTONEAREST, MONITORINFO},
    System::LibraryLoader::GetModuleHandleW,
    UI::{Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        HiDpi::GetDpiForWindow,
        WindowsAndMessaging::*},
};
use crate::{config::{BarMonitors, TaskbarCfg, Theme}, events::WM_APP_NATIVE_TASKBAR};
use super::explorer;
use crate::{events::{AppEvent, EventSender}, render::{device::RenderDevice, island::IslandVisual},
    ui::painter::{TextCache, draw_on}, layout::RectF, config::Rgba};
use windows::Foundation::Numerics::Vector2;

pub(crate) const TIMER_LAYOUT: usize = 17;

thread_local! {
    static STYLE: RefCell<Style> = RefCell::new(Style::default());
    static WATCHED: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    static TARGET: Cell<HWND> = Cell::new(HWND::default());
    static POSTED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Bounds { x: i32, y: i32, w: i32, h: i32 }

/// Follow the shell window through its native edge slide, including when
/// the bottom of the window is below the desktop.
fn rail(r: RECT, m: RECT, dpi: u32, width: f32) -> Option<Bounds> {
    let (w, h) = (r.right-r.left, r.bottom-r.top);
    let inset = ((dpi.max(96) as f32/96.0)*2.0).round() as i32;
    if w < 16 || h < 16 { return None; }
    if w >= h && r.left >= m.left - 1 && r.right <= m.right + 1 &&
        r.bottom >= m.bottom - 1 && r.top <= m.bottom && h < (m.bottom - m.top) / 3 {
        let len = (w as f32 * width.clamp(20.0, 70.0) / 100.0).round() as i32;
        return Some(Bounds { x: r.left + (w - len) / 2, y: r.top, w: len, h: h - 2 * inset });
    }
    if r.left < m.left-1 || r.top < m.top-1 || r.right > m.right+1 || r.bottom > m.bottom+1 { return None; }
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
    visual: IslandVisual,
    visible: bool,
    // Only repaint or reposition when the actual appearance changes.
    last: Option<(Bounds, Rgba, u8, u32)>,
}
impl Drop for Decoration {
    fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.hwnd); } }
}
impl Decoration {
    fn new(dev: &RenderDevice) -> Option<Self> {
        register();
        unsafe {
            let h = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                w!("HwinilandNativeTaskbarRail"), w!(""), WS_POPUP,
                0, 0, 1, 1, None, None, Some(GetModuleHandleW(None).ok()?.into()), None
            ).ok()?;
            let Ok(visual) = IslandVisual::new(dev, h) else {
                let _ = DestroyWindow(h);
                return None;
            };
            Some(Self { hwnd: h, visual, visible: false, last: None })
        }
    }

    fn hide(&mut self) {
        // SW_HIDE preserves the surface and its paint key for the next reveal.
        if self.visible {
            unsafe { let _ = ShowWindow(self.hwnd, SW_HIDE); }
            self.visible = false;
        }
    }

    fn show(&mut self, b: Bounds, theme: &Theme, alpha: u8, dpi: u32, dev: &RenderDevice) -> windows::core::Result<()> {
        let key = (b, theme.tint, alpha, dpi);
        if self.visible && self.last == Some(key) { return Ok(()); }
        // Explorer animates the slide. Reuse the existing surface while only
        // the position changes so the glass travels with its buttons.
        if let Some((old, tint, opacity, scale)) = self.last
            && (old.w, old.h, tint, opacity, scale) == (b.w, b.h, theme.tint, alpha, dpi) {
            let flags = SWP_NOACTIVATE | SWP_NOSIZE |
                if self.visible { SWP_NOZORDER } else { SWP_SHOWWINDOW };
            unsafe { SetWindowPos(self.hwnd, Some(HWND_TOPMOST), b.x, b.y, 0, 0, flags)?; }
            self.visible = true;
            self.last = Some(key);
            return Ok(());
        }
        let scale = dpi.max(96) as f32 / 96.0;
        let size = Vector2 { x: b.w as f32, y: b.h as f32 };
        let radius = size.x.min(size.y) * 0.27 / scale;
        self.visual.resize_content(dev, size.x, size.y)?;
        self.visual.set_shape(size, Vector2::default(), radius * scale, None, 0.0, false)?;
        let body = RectF { x: 0.0, y: 0.0, w: size.x / scale, h: size.y / scale };
        draw_on(self.visual.content_surface(), &dev.dwrite, &TextCache::default(), theme, scale, |p| {
            let c = theme.tint;
            // Explorer paints the icons underneath this transparent window.
            // Stronger edge colour keeps their centres readable.
            p.round_rect_stroke(body.inset(1.0), (radius - 1.0).max(0.0), 1.0, c);
        })?;
        unsafe {
            SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA)?;
            SetWindowPos(self.hwnd, Some(HWND_TOPMOST), b.x, b.y, b.w, b.h, SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
        }
        self.visible = true;
        self.last = Some(key);
        Ok(())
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
    if hwnd.is_invalid() || child != 0 { return; }
    let top = WATCHED.with_borrow(|w| w.contains(&hwnd));
    if !top || event == EVENT_OBJECT_REORDER {
        if object != OBJID_WINDOW.0 && object != OBJID_CLIENT.0 { return; }
        let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
        if WATCHED.with_borrow(|w| w.contains(&root)) && !TARGET.get().is_invalid() {
            // Explorer animates the task list when pins, apps or tray items change.
            unsafe { SetTimer(Some(TARGET.get()), TIMER_LAYOUT, 80, None); }
        }
        return;
    }
    if object != OBJID_WINDOW.0 { return; }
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
    render: Option<(RenderDevice, Theme, EventSender)>,
    spans: std::collections::HashMap<isize, (std::time::Instant, Vec<(i32, i32)>)>,
    watchdog: Option<super::watchdog::Watchdog>,
    pending: std::collections::HashSet<isize>,
    paused: bool,
    hooks: Vec<Hook>,
    bars: Vec<(HWND, Option<Decoration>)>,
}

impl Style {
    fn clear_shell(&mut self) {
        WATCHED.with_borrow_mut(Vec::clear);
        self.hooks.clear();
        self.spans.clear();
        self.pending.clear();
        for (shell, _) in &self.bars { region::restore(*shell); }
        self.bars.clear();
        self.watchdog = None;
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
        for (first, last) in [(EVENT_OBJECT_DESTROY, EVENT_OBJECT_REORDER),
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE)] {
            let hook = unsafe { SetWinEventHook(first, last,
                None, Some(on_shell_event), pid, 0, WINEVENT_OUTOFCONTEXT) };
            // Do not display an ornament when we cannot reliably track auto-hide.
            if hook.is_invalid() { self.clear_shell(); return; }
            self.hooks.push(Hook(hook));
        }
        self.watchdog = super::watchdog::spawn().map_err(|e| crate::log::debug(&e)).ok();
        self.bars = handles.into_iter().map(|h|(h,None)).collect();
        self.refresh();
    }
    fn refresh(&mut self) { self.refresh_layout(false); }

    fn refresh_layout(&mut self, force: bool) {
        if !self.enabled { return; }
        let Some(_) = &self.render else { return };
        // Only hide the shell surface while a working floating dock exists.
        // Explorer remains alive; the watchdog restores its region on exit.
        for (shell, decoration) in &mut self.bars {
            if let Some(d) = decoration { d.hide(); }
            let mut rect = RECT::default();
            if self.paused || self.watchdog.is_none() || !super::floating()
                || unsafe { GetWindowRect(*shell, &mut rect) }.is_err()
                || region::suppress(*shell, rect).is_none() {
                region::restore(*shell);
            }
        }
    }
}

/// Measure all clusters off the UI thread, including detached Widgets buttons.
fn button_groups(id: isize) -> Option<Vec<(i32, i32)>> {
    use windows::Win32::{System::Com::*, UI::Accessibility::*};
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let span = (|| -> Option<Vec<(i32, i32)>> {
            let shell = HWND(id as *mut _);
            let ui: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
            let root = ui.ElementFromHandle(shell).ok()?;
            let bounds = root.CurrentBoundingRectangle().ok()?;
            let cache = ui.CreateCacheRequest().ok()?;
            cache.AddProperty(UIA_ControlTypePropertyId).ok()?;
            cache.AddProperty(UIA_BoundingRectanglePropertyId).ok()?;
            let nodes = root.FindAllBuildCache(TreeScope_Descendants, &ui.CreateTrueCondition().ok()?, &cache).ok()?;
            let mut tray = RECT::default();
            let limit = FindWindowExW(Some(shell), None, w!("TrayNotifyWnd"), None).ok()
                .and_then(|h| GetWindowRect(h, &mut tray).ok()).map_or(bounds.right, |_| tray.left);
            let mut buttons = Vec::new();
            for i in 0..nodes.Length().ok()?.min(256) {
                let Ok(node) = nodes.GetElement(i) else { continue };
                let Ok(kind) = node.CachedControlType() else { continue };
                if !matches!(kind, UIA_ButtonControlTypeId | UIA_ListItemControlTypeId | UIA_EditControlTypeId) { continue; }
                let Ok(r) = node.CachedBoundingRectangle() else { continue };
                if r.left < bounds.left || r.right > limit || r.right <= r.left ||
                    r.bottom <= bounds.top || r.top >= bounds.bottom { continue; }
                buttons.push((r.left, r.right));
            }
            // Widgets can sit alone on the opposite side of the desktop.
            // Keep the longest contiguous cluster, including Start and Search.
            buttons.sort_unstable();
            let mut groups: Vec<(i32, i32)> = Vec::new();
            let gap = (bounds.bottom - bounds.top).max(8);
            for (left, right) in buttons {
                if let Some(last) = groups.last_mut() && left - last.1 <= gap {
                    last.1 = last.1.max(right);
                } else {
                    groups.push((left, right));
                }
            }
            Some(groups)
        })();
        CoUninitialize();
        span
    }
}

pub fn buttons(id: isize, span: Vec<(i32, i32)>) {
    STYLE.with_borrow_mut(|s| {
        s.pending.remove(&id);
        if s.bars.iter().any(|(h, _)| h.0 as isize == id) {
            s.spans.insert(id, (std::time::Instant::now(), span));
            s.refresh();
        }
    });
}

pub fn sync(cfg: &TaskbarCfg, theme: &Theme, tx: &EventSender, dev: &RenderDevice) {
    TARGET.set(tx.hwnd());
    STYLE.with_borrow_mut(|s| {
        let rebuild = s.enabled != cfg.enabled || s.monitors != cfg.monitors ||
            (cfg.enabled && s.hooks.is_empty());
        s.enabled = cfg.enabled;
        s.monitors = cfg.monitors;
        s.width = cfg.native_width;
        s.opacity = cfg.native_opacity;
        s.render = cfg.enabled.then(|| (dev.clone(), theme.clone(), tx.clone()));
        if rebuild { s.rebuild(); } else { s.refresh(); }
    });
}
pub fn theme(theme: &Theme) {
    STYLE.with_borrow_mut(|s| {
        if let Some((_, current, _)) = &mut s.render {
            if current.tint != theme.tint { *current = theme.clone(); s.refresh(); }
        }
    });
}
pub(super) fn protected() -> bool {
    STYLE.with_borrow(|s| s.enabled && s.watchdog.is_some() && !s.bars.is_empty())
}
pub fn foreground() {
    STYLE.with_borrow_mut(|s| {
        if !s.enabled { return; }
        s.refresh();
    });
}
pub fn pause(paused: bool) {
    STYLE.with_borrow_mut(|s| { if s.paused != paused { s.paused = paused; s.refresh(); } });
}
pub fn shell_changed() { STYLE.with_borrow_mut(Style::rebuild); }
pub fn layout_changed() {
    STYLE.with_borrow_mut(|s| s.refresh_layout(true));
}
/// A work-area or colour broadcast is not a shell restart; avoid reallocating windows/hooks.
pub fn settings_changed() { STYLE.with(|s| { if let Ok(mut s) = s.try_borrow_mut() { s.refresh(); } }); }
pub fn on_message() { POSTED.set(false); STYLE.with_borrow_mut(Style::refresh); }
pub fn shutdown() {
    TARGET.set(HWND::default()); POSTED.set(false);
    STYLE.with_borrow_mut(|s| { s.enabled = false; s.clear_shell(); s.render = None; });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rect(left:i32,top:i32,right:i32,bottom:i32)->RECT { RECT { left,top,right,bottom } }
    #[test]
    fn centered_bottom_rail() {
        assert_eq!(rail(rect(0,1040,1920,1080),rect(0,0,1920,1080),96,40.0),
            Some(Bounds{x:576,y:1040,w:768,h:36}));
    }
    #[test]
    fn sliding_shell_keeps_the_dock_shape() {
        assert!(rail(rect(0,1078,1920,1118),rect(0,0,1920,1080),96,40.0).is_some());
    }
    #[test]
    fn side_bar_on_negative_monitor() {
        assert_eq!(rail(rect(-1280,0,-1232,720),rect(-1280,0,0,720),144,50.0),
            Some(Bounds{x:-1277,y:180,w:42,h:360}));
    }
    #[test]
    fn right_side_bar_on_negative_monitor() {
        assert_eq!(rail(rect(-48,0,0,720),rect(-1280,0,0,720),144,50.0),
            Some(Bounds{x:-45,y:180,w:42,h:360}));
    }

}
