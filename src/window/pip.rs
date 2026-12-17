//! Automatic, local DWM preview for explicitly identified video sessions.
use std::cell::{Cell, RefCell};
use windows::core::{BOOL, Result, w};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH, GetMonitorInfoW, MONITORINFO, MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use crate::music::MediaSnapshot;

#[derive(Clone, Copy)]
struct Preview { hwnd: HWND, source: HWND, thumb: isize, pid: u32, button: HWND, detached: bool }
thread_local! {
    static ACTIVE: Cell<Option<Preview>> = const { Cell::new(None) };
    static VIDEO: RefCell<Option<(String, String, bool)>> = const { RefCell::new(None) };
}
const BUTTON: usize = 1;
const HEADER: i32 = 32;

pub fn media(s: Option<&MediaSnapshot>) {
    let next = s.filter(|s| s.playing && !s.app_id.is_empty() && s.video && browser(&s.app_id)).map(|s| (s.app_id.clone(), s.title.clone(), s.video));
    let changed = VIDEO.with(|v| { let mut v = v.borrow_mut(); let changed = v.as_ref().map(|x| &x.0) != next.as_ref().map(|x| &x.0) || v.as_ref().map(|x| &x.1) != next.as_ref().map(|x| &x.1); *v = next; changed });
    if changed { close(); }
}
pub fn close() {
    if let Some(p) = ACTIVE.with(|s| s.get()) { unsafe { let _ = DestroyWindow(p.hwnd); } }
}
fn browser(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    let id = id.rsplit(['\\', '/']).next().unwrap_or(&id);
    ["chrome", "msedge", "firefox", "brave", "opera", "vivaldi"].iter().any(|name| {
        id == *name || id == format!("{name}.exe") || id.starts_with(&format!("{name}.")) || id.starts_with(&format!("{name}-"))
    })
}
fn matches_app(id: &str, aumid: Option<&str>, exe: &str) -> bool {
    if aumid.is_some_and(|a| a.eq_ignore_ascii_case(id)) { return true; }
    if !exe.is_empty() && id.eq_ignore_ascii_case(exe) { return true; }
    let exe = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    let id = id.rsplit(['\\', '/']).next().unwrap_or(id);
    let stem = std::path::Path::new(exe).file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if stem.is_empty() { return false; }
    let id = id.to_ascii_lowercase();
    let stem = stem.to_ascii_lowercase();
    id == stem || id == format!("{stem}.exe") || (browser(&id) && (id.starts_with(&format!("{stem}.")) || id.starts_with(&format!("{stem}-"))))
}
fn title_matches(media: &str, window: &str) -> bool {
    let media = media.trim().to_lowercase();
    media.chars().count() >= 4 && window.to_lowercase().contains(&media)
}
fn source_for(id: &str, title: &str, video: bool) -> Option<HWND> {
    let candidates: Vec<_> = crate::taskbar::winwatch::enum_tasks().into_iter().filter(|t| browser(&t.exe) && matches_app(id, t.aumid.as_deref(), &t.exe)).filter(|t| unsafe {
        let h = HWND(t.hwnd as *mut _); IsWindow(Some(h)).as_bool() && IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool()
    }).collect();
    let mut matching = candidates.iter().filter(|t| title_matches(title, &t.title));
    if let Some(first) = matching.next() {
        if matching.next().is_none() { return Some(HWND(first.hwnd as *mut _)); }
        return None;
    }
    if video && candidates.len() == 1 { return Some(HWND(candidates[0].hwnd as *mut _)); }
    None
}
pub fn refresh(owner: HWND, visible: bool) -> bool {
    let id = VIDEO.with(|v| v.borrow().clone());
    let Some((id, title, video)) = id else { close(); return false; };
    if let Some(p) = ACTIVE.with(|s| s.get()) {
        let valid = unsafe { let mut pid = 0; GetWindowThreadProcessId(p.source, Some(&mut pid)); IsWindow(Some(p.source)).as_bool() && pid == p.pid && IsWindowVisible(p.source).as_bool() && !IsIconic(p.source).as_bool() };
        if valid { if !visible && !p.detached { let _ = unsafe { ShowWindow(p.hwnd, SW_HIDE) }; return true; } if !p.detached { dock(owner, p.hwnd); } if !unsafe { IsWindowVisible(p.hwnd) }.as_bool() { let _ = unsafe { ShowWindow(p.hwnd, SW_SHOWNOACTIVATE) }; } return true; }
        close();
    }
    if !visible { return true; }
    if let Some(source) = source_for(&id, &title, video) {
        if let Err(e) = open(owner, source) { crate::log::debug(&format!("PiP: DWM preview failed: {e}")); }
    }
    true
}
fn dock(owner: HWND, hwnd: HWND) {
    unsafe {
        let mut r = RECT::default();
        if GetWindowRect(owner, &mut r).is_err() { return; }
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() { return; }
        let work = mi.rcWork;
        let scale = windows::Win32::UI::HiDpi::GetDpiForWindow(owner).max(96) as f32 / 96.0;
        let w = ((320.0*scale) as i32).min(work.right-work.left).max(1);
        let h = ((220.0*scale) as i32).min(work.bottom-work.top).max(1);
        let x = ((r.left+r.right-w)/2).clamp(work.left, work.right-w);
        let y = (if r.bottom+8+h <= work.bottom { r.bottom+8 } else { r.top-h-8 }).clamp(work.top, work.bottom-h);
        let mut current = RECT::default();
        if GetWindowRect(hwnd, &mut current).is_ok() && current.left == x && current.top == y
            && current.right - current.left == w && current.bottom - current.top == h { return; }
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x,y,w,h,SWP_NOACTIVATE);
    }
}
fn open(owner: HWND, source: HWND) -> Result<()> {
    unsafe {
        let mut pid = 0; GetWindowThreadProcessId(source, Some(&mut pid));
        if pid == 0 || pid == std::process::id() { return Ok(()); }
        let inst = GetModuleHandleW(None)?;
        let class = w!("HwinilandAutoVideo");
        let wc = WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(proc), hInstance: inst.into(), hCursor: LoadCursorW(None, IDC_ARROW)?, hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0), lpszClassName: class, ..Default::default() };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW, class, w!("Hwiniland Video"), WS_OVERLAPPED | WS_CAPTION | WS_THICKFRAME | WS_CLIPCHILDREN, 0,0,320,220,None,None,Some(inst.into()),None)?;
        let thumb = match DwmRegisterThumbnail(hwnd, source) { Ok(t) => t, Err(e) => { let _ = DestroyWindow(hwnd); return Err(e); } };
        let button = match CreateWindowExW(WINDOW_EX_STYLE(0), w!("BUTTON"), w!("Pop out"), WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0,0,100,HEADER,Some(hwnd),Some(HMENU(BUTTON as *mut _)),Some(inst.into()),None) { Ok(b) => b, Err(e) => { let _ = DwmUnregisterThumbnail(thumb); let _ = DestroyWindow(hwnd); return Err(e); } };
        ACTIVE.with(|s| s.set(Some(Preview { hwnd,source,thumb,pid,button,detached:false })));
        let round = DWMWCP_ROUNDSMALL;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, (&round as *const DWM_WINDOW_CORNER_PREFERENCE).cast(), size_of_val(&round) as u32);
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&dark as *const BOOL).cast(), size_of_val(&dark) as u32);
        dock(owner,hwnd);
        if let Err(e) = fit(ACTIVE.with(|s| s.get()).unwrap()) { close(); return Err(e); }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        Ok(())
    }
}
fn fit(p: Preview) -> Result<()> {
    unsafe {
        let mut r = RECT::default(); GetClientRect(p.hwnd,&mut r)?;
        let w = r.right-r.left; let h = r.bottom-r.top-HEADER;
        let _ = MoveWindow(p.button,0,h.max(0),w.max(1),HEADER,true);
        let s = DwmQueryThumbnailSourceSize(p.thumb)?;
        if w <= 0 || h <= 0 || s.cx <= 0 || s.cy <= 0 { return Ok(()); }
        let k = (w as f64/s.cx as f64).min(h as f64/s.cy as f64);
        let (a,b) = ((s.cx as f64*k) as i32,(s.cy as f64*k) as i32);
        let (x,y) = ((w-a)/2,(h-b)/2);
        DwmUpdateThumbnailProperties(p.thumb,&DWM_THUMBNAIL_PROPERTIES { dwFlags:DWM_TNP_RECTDESTINATION|DWM_TNP_VISIBLE|DWM_TNP_OPACITY,rcDestination:RECT {left:x,top:y,right:x+a,bottom:y+b},opacity:255,fVisible:BOOL(1),..Default::default() })
    }
}
unsafe extern "system" fn proc(hwnd: HWND,msg:u32,wp:WPARAM,lp:LPARAM)->LRESULT {
    unsafe {
        if let Some(mut p) = ACTIVE.with(|s| s.get()).filter(|p| p.hwnd==hwnd) {
            match msg {
                WM_SIZE => { let _ = fit(p); }
                WM_COMMAND if wp.0 & 0xffff == BUTTON => { p.detached = !p.detached; ACTIVE.with(|s| s.set(Some(p))); let _ = SetWindowTextW(p.button,if p.detached {w!("Dock back")} else {w!("Pop out")}); return LRESULT(0); }
                WM_NCLBUTTONDOWN if !p.detached => { return LRESULT(0); }
                WM_CLOSE => { return LRESULT(0); }
                WM_DESTROY => { ACTIVE.with(|s| s.set(None)); let _ = DwmUnregisterThumbnail(p.thumb); }
                _ => {}
            }
        }
        DefWindowProcW(hwnd,msg,wp,lp)
    }
}

#[cfg(test)]
mod tests {
    use super::{browser, matches_app, title_matches};
    #[test]
    fn source_matching_is_exact() {
        assert!(matches_app("Chrome", None, "chrome.exe"));
        assert!(browser(r"C:\Program Files\Google\Chrome\Application\chrome.exe"));
        assert!(matches_app("Chrome", None, r"C:\Program Files\Google\Chrome\Application\chrome.exe"));
        assert!(!browser("Spotify.exe"));
        assert!(matches_app("Player!App", Some("player!app"), ""));
        assert!(!matches_app("Chrome", None, "otherchrome.exe"));
        assert!(!matches_app("", None, ""));
        assert!(matches_app("Chrome.123", None, "chrome.exe"));
        assert!(title_matches("Example video", "Example Video - Chrome"));
        assert!(!title_matches("a", "Example Video"));
    }
}
