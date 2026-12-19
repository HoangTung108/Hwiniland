//! Control only the supported Explorer auto-hide setting. Explorer is still
//! solely responsible for edge reveal, hover, animation, buttons and focus.
//! Uses the existing foreground notifications; no timer, cursor hook or worker.
use std::{cell::{Cell, RefCell}, path::PathBuf};
use windows::Win32::{
    Foundation::{HWND, LPARAM, RECT, WPARAM},
    Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITOR_DEFAULTTONEAREST, MONITORINFO},
    System::Threading::GetCurrentProcessId,
    UI::{
        Shell::{ABM_GETSTATE, ABM_SETSTATE, ABS_ALWAYSONTOP, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage},
        WindowsAndMessaging::{GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, GetWindowLongW,
            IsZoomed, IsIconic, IsWindowArranged, GWL_EXSTYLE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, PostMessageW},
    },
};
use crate::{config::NativeTaskbarBehavior, events::WM_APP_NATIVE_VISIBILITY, log, monitors};
use super::{explorer, winwatch};

thread_local! {
    static STATE: RefCell<Policy> = RefCell::new(Policy::default());
    static OWNER: Cell<HWND> = Cell::new(HWND::default());
    static POSTED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Default)]
struct Policy {
    mode: NativeTaskbarBehavior,
    /// Bound retries while Explorer is changing the work area.
    retry_after: Option<(bool, std::time::Instant)>,
    /// Capture the Windows preference before changing it, only once per session.
    baseline: Option<bool>,
    /// Until configured, leave all Windows settings alone.
    initialized: bool,
}

fn marker() -> PathBuf {
    crate::config::data_dir().join("native-taskbar-autohide.txt")
}
fn read_original() -> std::io::Result<Option<bool>> {
    match std::fs::read_to_string(marker()) {
        Ok(s) => match s.trim() {
            "0" => Ok(Some(false)),
            "1" => Ok(Some(true)),
            _ => Err(std::io::Error::new(std::io::ErrorKind::InvalidData,"invalid native taskbar marker")),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn write_original(value: bool) -> std::io::Result<()> {
    let path = marker();
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, if value { "1\n" } else { "0\n" })?;
    std::fs::rename(&temp, &path)
}
fn clear_original() {
    if let Err(e) = std::fs::remove_file(marker()) {
        if e.kind() != std::io::ErrorKind::NotFound {
            log::debug(&format!("native taskbar marker: {e}"));
        }
    }
}

fn shell_state() -> u32 {
    let mut data = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, ..Default::default() };
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut data) as u32 }
}
fn auto_hide(state: u32) -> bool { state & ABS_AUTOHIDE != 0 }
fn new_state(state: u32, desired: bool) -> u32 {
    (state & ABS_ALWAYSONTOP) | if desired { ABS_AUTOHIDE } else { 0 }
}
fn apply_shell(main: HWND, state: u32, desired: bool) {
    if auto_hide(state) == desired { return; }
    let mut data = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: main, lParam: LPARAM(new_state(state,desired) as isize), ..Default::default() };
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut data); }
}

fn restore_saved() {
    let original = match read_original() {
        Ok(Some(v)) => v,
        Ok(None) => return,
        Err(e) => { log::debug(&format!("native taskbar recovery: {e}")); return; }
    };
    let Some(main) = explorer::explorer_main_tray() else { return; };
    apply_shell(main, shell_state(), original);
    // ABM_SETSTATE reports success even on older shells; only remove the
    // marker once the requested state can actually be read back.
    if auto_hide(shell_state()) == original { clear_original(); }
}

/// Startup crash recovery: separate from the legacy "taskbar-hidden" marker.
/// Never changes taskbar visibility/work area directly.
pub fn recover_at_startup() { restore_saved(); }

/// Desktop/normal foreground -> visible. Maximized/snapped/fullscreen -> overlay.
/// A shell menu or our Settings window is not a change in the underlying app.
fn foreground_overlay() -> Option<bool> {
    if monitors::game_holds_screen() { return Some(true); }
    unsafe {
        let h = GetForegroundWindow();
        if h.is_invalid() || IsIconic(h).as_bool() { return None; }
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == 0 || pid == GetCurrentProcessId() { return None; }
        let class = winwatch::class_of(h);
        if monitors::is_desktop(&class) { return Some(false); }
        if matches!(class.as_str(),
            "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "NotifyIconOverflowWindow" |
            "TopLevelWindowForOverflowXamlIsland" | "XamlExplorerHostIslandWindow" |
            "Windows.UI.Core.CoreWindow" | "MultitaskingViewFrame" | "#32768") {
            return None;
        }
        if IsZoomed(h).as_bool() || IsWindowArranged(h).as_bool() { return Some(true); }
        // F11 and borderless players can retain caption/resize flags. Use
        // their actual monitor, independently of Game Mode and island location.
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut r = RECT::default();
        if GetWindowRect(h, &mut r).is_ok()
            && GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut info).as_bool()
        {
            let m = info.rcMonitor;
            if r.left <= m.left + 1 && r.top <= m.top + 1
                && r.right >= m.right - 1 && r.bottom >= m.bottom - 1 {
                return Some(true);
            }
        }
        let ex = GetWindowLongW(h,GWL_EXSTYLE) as u32;
        if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0) != 0 { return None; }
        Some(false)
    }
}

fn desired(mode: NativeTaskbarBehavior, covering: Option<bool>) -> Option<bool> {
    match mode {
        NativeTaskbarBehavior::Windows => None,
        NativeTaskbarBehavior::Smart => covering,
        NativeTaskbarBehavior::Overlay => Some(true),
    }
}

impl Policy {
    fn update(&mut self) {
        if !self.initialized { return; }
        if self.mode == NativeTaskbarBehavior::Windows {
            // This mode is only queued on mode changes or shell restarts,
            // not on foreground events. Retry pending crash recovery too.
            restore_saved();
            self.baseline = None;
            self.retry_after = None;
            return;
        }
        let covering = if self.mode == NativeTaskbarBehavior::Smart { foreground_overlay() } else { None };
        let Some(want) = desired(self.mode, covering) else { return; };
        if self.retry_after.is_some_and(|(requested, until)| requested == want && std::time::Instant::now() < until) {
            return;
        }
        let Some(main) = explorer::explorer_main_tray() else { return; };
        let state = shell_state();
        if auto_hide(state) != want {
            // If Explorer was unavailable on the recovery path, honour the
            // earlier baseline rather than capturing an altered preference.
            if self.baseline.is_none() {
                let baseline = match read_original() {
                    Ok(Some(v)) => v,
                    Ok(None) => {
                        let v = auto_hide(state);
                        if let Err(e) = write_original(v) {
                            log::debug(&format!("native taskbar: cannot save Windows preference: {e}"));
                            return;
                        }
                        v
                    },
                    Err(e) => { log::debug(&format!("native taskbar: {e}")); return; }
                };
                self.baseline = Some(baseline);
            }
            apply_shell(main,state,want);
            self.retry_after = Some((want, std::time::Instant::now() + std::time::Duration::from_millis(250)));
        } else {
            self.retry_after = None;
        }
    }
}

fn queue() {
    let owner = OWNER.get();
    if !owner.is_invalid() && !POSTED.replace(true) {
        if unsafe { PostMessageW(Some(owner),WM_APP_NATIVE_VISIBILITY,WPARAM(0),LPARAM(0)) }.is_err() {
            POSTED.set(false);
        }
    }
}

pub fn sync(mode: NativeTaskbarBehavior, owner: HWND) {
    OWNER.set(owner);
    let changed = STATE.with_borrow_mut(|s| {
        if s.initialized && s.mode == mode { return false; }
        s.initialized = true;
        s.mode = mode;
        s.retry_after = None;
        true
    });
    if changed { queue(); }
}

pub fn foreground() {
    if STATE.with(|s| s.try_borrow().is_ok_and(|s| s.initialized && s.mode != NativeTaskbarBehavior::Windows)) { queue(); }
}
pub fn shell_changed() {
    STATE.with(|s| { if let Ok(mut s) = s.try_borrow_mut() { s.retry_after = None; } });
    queue();
}
pub fn on_message() {
    POSTED.set(false);
    // Shell calls may synchronously dispatch notifications; never re-enter.
    STATE.with(|s| { if let Ok(mut p) = s.try_borrow_mut() { p.update(); } });
}
pub fn shutdown() {
    OWNER.set(HWND::default());
    POSTED.set(false);
    STATE.with_borrow_mut(|s| {
        if s.initialized { restore_saved(); }
        *s = Policy::default();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_modes() {
        use NativeTaskbarBehavior::*;
        assert_eq!(desired(Windows,Some(true)),None);
        assert_eq!(desired(Smart,Some(true)),Some(true));
        assert_eq!(desired(Smart,Some(false)),Some(false));
        assert_eq!(desired(Smart,None),None);
        assert_eq!(desired(Overlay,None),Some(true));
    }
    #[test]
    fn auto_hide_preserves_shell_flags() {
        assert_eq!(new_state(ABS_ALWAYSONTOP,true),ABS_ALWAYSONTOP|ABS_AUTOHIDE);
        assert_eq!(new_state(ABS_ALWAYSONTOP|ABS_AUTOHIDE,false),ABS_ALWAYSONTOP);
    }
}
