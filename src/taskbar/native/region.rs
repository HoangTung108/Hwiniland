//! Keep only the central group of Explorer buttons visible. All input stays with Explorer.
use windows::core::w;
use windows::Win32::{
    Foundation::{HANDLE, HWND, RECT},
    Graphics::Gdi::{CreateRectRgn, CreateRoundRectRgn, DeleteObject, EqualRgn,
        GetWindowRgn, HRGN, RGN_ERROR, SetWindowRgn},
    UI::WindowsAndMessaging::{FindWindowExW, GetPropW, GetWindowRect, RemovePropW, SetPropW},
};
use super::{Bounds, explorer};

const OWNER: windows::core::PCWSTR = w!("Hwiniland.NativeDock.Owner");

struct Region(HRGN);

impl Drop for Region {
    fn drop(&mut self) {
        unsafe { let _ = DeleteObject(self.0.into()); }
    }
}

impl Region {
    fn new(handle: HRGN) -> Option<Self> {
        (!handle.is_invalid()).then(|| Self(handle))
    }
}

/// The marker belongs to the window, so it disappears when Explorer restarts.
/// A watchdog for a previous instance must never reset a new instance's dock.
fn reset(shell: HWND, pid: Option<u32>) {
    unsafe {
        let owner = GetPropW(shell, OWNER).0 as usize;
        if owner == 0 || pid.is_some_and(|p| owner != p as usize) { return; }
        if SetWindowRgn(shell, None, true) != 0 {
            let _ = RemovePropW(shell, OWNER);
        }
    }
}

pub(super) fn restore(shell: HWND) {
    reset(shell, Some(std::process::id()));
}

pub(crate) fn recover(pid: Option<u32>) {
    for shell in explorer::explorer_trays() { reset(shell, pid); }
}

fn child(shell: HWND, class: windows::core::PCWSTR) -> Option<RECT> {
    unsafe {
        let h = FindWindowExW(Some(shell), None, class, None).ok()?;
        let mut r = RECT::default();
        GetWindowRect(h, &mut r).ok()?;
        (r.right > r.left).then_some(r)
    }
}

pub(super) fn tray_limit(shell: HWND, bar: RECT) -> i32 {
    child(shell, w!("TrayNotifyWnd")).map_or(bar.right, |r| r.left)
}

/// Hide only the right-hand notification area, leaving the native task
/// buttons, Start and Explorer's window/work-area management untouched.
/// Fail open when the shell does not expose a trustworthy tray rectangle.
pub(super) fn hide_tray(shell: HWND, bar: RECT) -> Option<()> {
    let tray = child(shell, w!("TrayNotifyWnd"))?;
    let (w, h) = (bar.right - bar.left, bar.bottom - bar.top);
    let end = tray.left - bar.left;
    if w <= h || end <= w / 2 || end >= w || tray.right < bar.right - h
        || tray.top > bar.top + h / 2 || tray.bottom < bar.bottom - h / 2 {
        return None;
    }
    install(shell, bar, Region::new(unsafe { CreateRectRgn(0, 0, end, h) })?)
}

/// Some Explorer versions expose the task pane but no individual buttons.
/// Include Start and the mirrored half of a centred task list in that case.
pub(super) fn pane_span(shell: HWND, bar: RECT) -> Option<(i32, i32)> {
    let pane = child(shell, w!("ReBarWindow32"))?;
    let h = bar.bottom - bar.top;
    let left = (pane.left - 2 * h).max(bar.left);
    let right = if left > bar.left {
        pane.right.max(bar.right - (left - bar.left))
    } else { pane.right + h };
    let end = tray_limit(shell, bar);
    (left < right.min(end)).then_some((left, right.min(end)))
}

pub(super) fn apply(shell: HWND, bar: RECT, dock: Bounds) -> Option<()> {
    let (w, h) = (bar.right - bar.left, bar.bottom - bar.top);
    let (x, y) = (dock.x - bar.left, dock.y - bar.top);
    if w <= h || x < 0 || y < 0 || x + dock.w > w || y + dock.h > h { return None; }
    let radius = (dock.h as f32 * 0.54).round() as i32;
    let shape = Region::new(unsafe {
        CreateRoundRectRgn(x, y, x + dock.w + 1, y + dock.h + 1, radius, radius)
    })?;
    install(shell, bar, shape)
}

/// Keep the shell window alive for its buttons, hotkeys and tray providers.
/// The floating dock handles the bottom edge, including reveal.
pub(super) fn suppress(shell: HWND, bar: RECT) -> Option<()> {
    install(shell, bar, Region::new(unsafe { CreateRectRgn(0, 0, 0, 0) })?)
}

fn install(shell: HWND, bar: RECT, shape: Region) -> Option<()> {
    let (w, h) = (bar.right - bar.left, bar.bottom - bar.top);
    let current = Region::new(unsafe { CreateRectRgn(0, 0, 0, 0) })?;
    let existing = unsafe { GetWindowRgn(shell, current.0) } != RGN_ERROR;
    let owner = unsafe { GetPropW(shell, OWNER) }.0 as usize;
    let pid = std::process::id() as usize;
    // Do not take over an existing custom shape from another shell utility.
    if owner != 0 && owner != pid { return None; }
    if existing && owner == 0 {
        let full = Region::new(unsafe { CreateRectRgn(0, 0, w, h) })?;
        if !unsafe { EqualRgn(current.0, full.0) }.as_bool() { return None; }
    }

    unsafe {
        if existing && EqualRgn(current.0, shape.0).as_bool() { return Some(()); }
        if owner == 0 { SetPropW(shell, OWNER, Some(HANDLE(pid as *mut _))).ok()?; }
        if SetWindowRgn(shell, Some(shape.0), true) == 0 {
            if owner == 0 { let _ = RemovePropW(shell, OWNER); }
            return None;
        }
        // Windows owns a successfully installed region.
        std::mem::forget(shape);
    }
    Some(())
}
