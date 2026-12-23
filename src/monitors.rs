//! Monitor enumeration (Win32) plus pure monitor selection and fullscreen detection.

use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use windows::core::BOOL;

use crate::config::FollowMode;
use crate::layout::RectI;

/// All connected monitors with their full rectangles and DPI scale.
pub fn enumerate() -> Vec<MonitorInfo> {
    unsafe extern "system" fn collect(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        list.push(h);
        BOOL(1)
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut handles as *mut _ as isize));
    }
    handles.into_iter().filter_map(info_for).collect()
}

/// Monitor info for one HMONITOR; `None` if Windows can't describe it.
/// The work area of the monitor whose rectangle is `screen`, as it is now
/// (bars along its edges left out); `None` when Windows can't say.
pub fn work_area(screen: RectI) -> Option<RectI> {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromRect};
    let r = RECT { left: screen.left, top: screen.top, right: screen.right, bottom: screen.bottom };
    unsafe {
        let h = MonitorFromRect(&r, MONITOR_DEFAULTTONULL);
        if h.is_invalid() {
            return None;
        }
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(h, &mut mi).as_bool() {
            return None;
        }
        let w = mi.rcWork;
        Some(RectI { left: w.left, top: w.top, right: w.right, bottom: w.bottom })
    }
}

pub fn info_for(h: HMONITOR) -> Option<MonitorInfo> {
    unsafe {
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(h, &mut mi as *mut _ as *mut _).as_bool() {
            return None;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let r = mi.monitorInfo.rcMonitor;
        let name_len = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
        Some(MonitorInfo {
            id: String::from_utf16_lossy(&mi.szDevice[..name_len]),
            rect: RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
            scale: dx as f32 / 96.0,
            primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MonitorInfo {
    /// Device name, e.g. `\\.\DISPLAY1`.
    pub id: String,
    /// Full monitor rectangle (not the work area) in physical pixels.
    pub rect: RectI,
    /// DPI / 96.
    pub scale: f32,
    pub primary: bool,
}

/// Chooses the monitor for the island. Falls back to the primary, then the
/// first monitor; `None` only when there are no monitors.
pub fn pick_monitor<'a>(
    mode: FollowMode,
    fixed: Option<&str>,
    cursor_monitor: Option<&str>,
    monitors: &'a [MonitorInfo],
) -> Option<&'a MonitorInfo> {
    let by_id = |id: Option<&str>| id.and_then(|id| monitors.iter().find(|m| m.id == id));
    let preferred = match mode {
        FollowMode::Follow => by_id(cursor_monitor),
        FollowMode::Fixed => by_id(fixed),
        FollowMode::Primary => None,
        FollowMode::Auto => by_id(fixed).or_else(|| monitors.iter().find(|m| !m.primary)),
    };
    preferred
        .or_else(|| monitors.iter().find(|m| m.primary))
        .or_else(|| monitors.first())
}

/// Prefer an unobstructed secondary display, keeping the current display
/// within the same priority tier to avoid jumping between equivalent screens.
pub fn pick_auto<'a>(monitors: &'a [MonitorInfo], fixed: Option<&str>, current: Option<&str>, busy: impl Fn(&MonitorInfo) -> bool) -> Option<&'a MonitorInfo> {
    if let Some(m) = monitors.iter().find(|m| Some(m.id.as_str()) == fixed) {
        return Some(m);
    }
    monitors.iter().min_by_key(|m| (busy(m), m.primary, Some(m.id.as_str()) != current))
}

/// Window classes that cover the screen but are never "fullscreen apps".
const NEVER_FULLSCREEN: [&str; 4] = ["Progman", "WorkerW", "Shell_TrayWnd", "Windows.UI.Core.CoreWindow"];

/// The desktop's own window. It is behind everything, until "Show desktop"
/// lifts it before the windows that can't be minimised (games).
pub fn is_desktop(class_name: &str) -> bool {
    matches!(class_name, "Progman" | "WorkerW")
}

/// True when a window covers the whole monitor and isn't the desktop or shell.
pub fn is_fullscreen(window: RectI, monitor: RectI, class_name: &str) -> bool {
    if NEVER_FULLSCREEN.contains(&class_name) {
        return false;
    }
    window.left <= monitor.left
        && window.top <= monitor.top
        && window.right >= monitor.right
        && window.bottom >= monitor.bottom
}

/// Whether Windows says a Direct3D game holds the screen exclusively. Such
/// a game minimises when a window comes over it (#37), however it is framed.
pub fn game_holds_screen() -> bool {
    use windows::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
    // SAFETY: a plain query.
    unsafe { SHQueryUserNotificationState() }.is_ok_and(|s| s == QUNS_RUNNING_D3D_FULL_SCREEN)
}

/// A fullscreen browser or player alone is not evidence of a game.
fn game_window(class: &str, path: Option<&str>) -> bool {
    if matches!(class, "UnityWndClass" | "UnrealWindow" | "Valve001" | "RiotWindowClass") {
        return true;
    }
    let Some(path) = path else { return false };
    let path = path.to_ascii_lowercase();
    path.ends_with("-win64-shipping.exe") || path.ends_with("-win32-shipping.exe")
        || path.contains(r"\xboxgames\") || path.contains(r"\steamapps\common\")
}

/// Exclusive Direct3D or a recognized borderless fullscreen game.
pub fn game_mode_active() -> bool {
    use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST, MONITORINFO};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, GetWindowLongW, IsIconic, IsZoomed, GWL_STYLE, WS_CAPTION, WS_THICKFRAME};
    if game_holds_screen() { return true; }
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() || IsIconic(hwnd).as_bool() { return false; }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == GetCurrentProcessId() { return false; }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() { return false; }
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() { return false; }
        let w = RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
        let m = mi.rcMonitor;
        let screen = RectI { left: m.left, top: m.top, right: m.right, bottom: m.bottom };
        let framed = GetWindowLongW(hwnd, GWL_STYLE) as u32 & (WS_CAPTION.0 | WS_THICKFRAME.0) != 0;
        let class = crate::taskbar::winwatch::class_of(hwnd);
        if !is_fullscreen(w, screen, &class) || (framed && (IsZoomed(hwnd).as_bool() || w != screen)) {
            return false;
        }
        game_window(&class, crate::taskmgr::sys::exe_path(pid).as_deref())
    }
}

/// The monitor under the mouse cursor, if any.
pub fn cursor_monitor() -> Option<MonitorInfo> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    unsafe {
        let mut pt = POINT::default();
        GetCursorPos(&mut pt).ok()?;
        info_for(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FollowMode;

    #[test]
    fn fullscreen_apps_need_game_evidence() {
        assert!(!game_window("Chrome_WidgetWin_1", Some(r"C:\Browser\chrome.exe")));
        assert!(!game_window("QtWindow", Some(r"C:\Video\vlc.exe")));
        assert!(!game_window("Unknown", None));
        assert!(game_window("UnityWndClass", None));
        assert!(game_window("UnrealWindow", None));
        assert!(game_window("Unknown", Some(r"D:\SteamApps\Common\Game\game.exe")));
    }
    use crate::layout::RectI;

    fn mons() -> Vec<MonitorInfo> {
        vec![
            MonitorInfo { id: r"\.\DISPLAY1".into(), rect: RectI { left: 0, top: 0, right: 1920, bottom: 1080 }, scale: 1.0, primary: true },
            MonitorInfo { id: r"\.\DISPLAY2".into(), rect: RectI { left: 1920, top: 0, right: 4480, bottom: 1440 }, scale: 1.25, primary: false },
        ]
    }

    #[test]
    fn auto_prefers_clear_secondary_and_respects_fixed() {
        let m = mons();
        assert_eq!(pick_auto(&m, None, None, |_| false).unwrap().id, m[1].id);
        assert_eq!(pick_auto(&m, None, None, |x| !x.primary).unwrap().id, m[0].id);
        assert_eq!(pick_auto(&m, Some(&m[1].id), None, |_| true).unwrap().id, m[1].id);
        assert!(pick_auto(&[], None, None, |_| false).is_none());
    }

    #[test]
    fn pick_monitor_falls_back_to_primary_when_fixed_missing() {
        let m = mons();
        let p = pick_monitor(FollowMode::Fixed, Some(r"\.\DISPLAY9"), None, &m).unwrap();
        assert_eq!(p.id, r"\.\DISPLAY1");
    }

    #[test]
    fn pick_monitor_fixed_uses_named_monitor() {
        let m = mons();
        assert_eq!(pick_monitor(FollowMode::Fixed, Some(r"\.\DISPLAY2"), None, &m).unwrap().id, r"\.\DISPLAY2");
    }

    #[test]
    fn pick_monitor_follow_uses_cursor_monitor() {
        let m = mons();
        assert_eq!(pick_monitor(FollowMode::Follow, None, Some(r"\.\DISPLAY2"), &m).unwrap().id, r"\.\DISPLAY2");
    }

    #[test]
    fn pick_monitor_primary_ignores_cursor() {
        let m = mons();
        assert_eq!(pick_monitor(FollowMode::Primary, None, Some(r"\.\DISPLAY2"), &m).unwrap().id, r"\.\DISPLAY1");
    }

    #[test]
    fn pick_monitor_without_primary_uses_first() {
        let mut m = mons();
        m[0].primary = false;
        assert_eq!(pick_monitor(FollowMode::Primary, None, None, &m).unwrap().id, r"\.\DISPLAY1");
    }

    #[test]
    fn pick_monitor_empty_is_none() {
        assert!(pick_monitor(FollowMode::Follow, None, Some("x"), &[]).is_none());
    }

    #[test]
    fn fullscreen_requires_full_cover_and_ignores_desktop() {
        let m = RectI { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert!(is_fullscreen(m, m, "Chrome_WidgetWin_1"));
        assert!(!is_fullscreen(m, m, "WorkerW"));
        assert!(!is_fullscreen(m, m, "Progman"));
        assert!(!is_fullscreen(RectI { bottom: 1040, ..m }, m, "Chrome_WidgetWin_1"));
        let bigger = RectI { left: -8, top: -8, right: 1928, bottom: 1088 };
        assert!(is_fullscreen(bigger, m, "UnrealWindow"));
    }
}
