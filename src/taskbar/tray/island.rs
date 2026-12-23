//! Read Explorer's live notification buttons in an MTA. Keep UI Automation
//! objects on their owning thread and send only names and pictures to the UI.
use std::{cell::RefCell, sync::{Arc, mpsc}, time::Duration};
use windows::Win32::{System::Com::*, UI::Accessibility::*};
use windows::core::{w, PCWSTR};
use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::{FindWindowExW, FindWindowW}};
use crate::events::{AppEvent, EventSender};
use super::{held, host::OwnedIcon, settings};

#[derive(Debug, Clone)]
pub struct Item {
    pub id: u64,
    pub tip: String,
    pub exe: String,
    pub icon: Option<Arc<OwnedIcon>>,
}

#[derive(Default)]
struct Session {
    generation: u64,
    lifetime: Option<mpsc::Sender<()>>,
    items: Vec<Item>,
}
thread_local! { static SESSION: RefCell<Session> = RefCell::new(Session::default()); }

pub fn items() -> Vec<Item> {
    SESSION.with_borrow(|s| s.items.clone())
}

impl Item {
    pub fn bitmap(&self, dev: &crate::render::device::RenderDevice, size: u32)
        -> Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1>
    {
        self.icon.as_ref().and_then(|h| crate::render::image::icon_bitmap(dev, h.handle(), size).ok())
            .or_else(|| {
                // Explorer owns the UIA tray container. Its process path is
                // not the icon's application, so using explorer.exe here
                // turns every missing tray picture into a folder icon.
                let explorer = std::path::Path::new(&self.exe)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe"));
                (!self.exe.is_empty() && !explorer).then(|| crate::render::image::exe_icon(dev, &self.exe).ok()).flatten()
            })
    }
}

pub fn install(generation: u64, items: Vec<Item>) -> bool {
    SESSION.with_borrow_mut(|s| {
        if s.generation != generation || s.lifetime.is_none() { return false; }
        s.items = items;
        true
    })
}

pub fn close() {
    SESSION.with_borrow_mut(|s| {
        s.lifetime = None;
        s.items.clear();
    });
}

pub fn open(tx: EventSender) {
    let (send, recv) = mpsc::channel();
    let generation = SESSION.with_borrow_mut(|s| {
        s.generation = s.generation.wrapping_add(1);
        s.lifetime = Some(send);
        s.generation
    });
    let _ = std::thread::Builder::new().name("dynamic-tray".into()).spawn(move || unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() { return; }
        if let Ok(ui) = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
            loop {
                let items = enumerate(&ui).unwrap_or_default();
                tx.send(AppEvent::IslandTray(generation, items));
                if !matches!(recv.recv_timeout(Duration::from_secs(12)), Err(mpsc::RecvTimeoutError::Timeout)) { break; }
            }
        }
        CoUninitialize();
    });
}

fn enumerate(ui: &IUIAutomation) -> Option<Vec<Item>> {
    // Read Explorer's real notification areas, including secondary monitors.
    // The custom dock may hide these windows, but their UIA tree remains the
    // authoritative source for Windows' tray and overflow icons.
    let shells = crate::taskbar::explorer::explorer_trays();
    if shells.is_empty() { return None; }
    let mut out = Vec::new();
    unsafe {
        for shell in shells {
            let _ = collect(ui, shell, false, &mut out);
            // Older shells and Windows' hidden-icon store expose notification
            // buttons under a dedicated toolbar. This is collected even when
            // modern visible NotifyIconView nodes were found.
            if let Ok(tray) = FindWindowExW(Some(shell), None, w!("TrayNotifyWnd"), None)
                && let Ok(pager) = FindWindowExW(Some(tray), None, w!("SysPager"), None)
                && let Ok(toolbar) = FindWindowExW(Some(pager), None, w!("ToolbarWindow32"), None) {
                let _ = collect(ui, toolbar, true, &mut out);
            }
            for class in [w!("TopLevelWindowForOverflowXamlIsland"), w!("NotifyIconOverflowWindow")] {
                // The overflow may be top-level on older Explorer builds or a
                // child of Shell_TrayWnd on newer ones.
                let overflow = FindWindowW(class, PCWSTR::null())
                    .or_else(|_| FindWindowExW(Some(shell), None, class, None));
                if let Ok(overflow) = overflow {
                    let _ = collect(ui, overflow, true, &mut out);
                }
            }
        }
    }
    fill_pictures(&mut out);
    Some(out)
}

fn collect(ui: &IUIAutomation, shell: HWND, legacy: bool, out: &mut Vec<Item>) -> Option<()> {
    unsafe {
        let root = ui.ElementFromHandle(shell).ok()?;
        let cache = ui.CreateCacheRequest().ok()?;
        for prop in [UIA_ClassNamePropertyId, UIA_NamePropertyId, UIA_AutomationIdPropertyId, UIA_ControlTypePropertyId, UIA_ProcessIdPropertyId] {
            cache.AddProperty(prop).ok()?;
        }
        let nodes = root.FindAllBuildCache(TreeScope_Descendants, &ui.CreateTrueCondition().ok()?, &cache).ok()?;
        for i in 0..nodes.Length().ok()?.min(512) {
            let Ok(node) = nodes.GetElement(i) else { continue };
            let class = String::from_utf16_lossy(&node.CachedClassName().unwrap_or_default());
            let key = String::from_utf16_lossy(&node.CachedAutomationId().unwrap_or_default());
            if legacy {
                if node.CachedControlType().ok() != Some(UIA_ButtonControlTypeId) { continue; }
            } else if !class.ends_with("NotifyIconView") && key != "SystemTrayIcon"
                && !key.starts_with("SystemTray.NotifyIcon") { continue; }
            let tip = String::from_utf16_lossy(&node.CachedName().unwrap_or_default());
            if !tip.trim().is_empty() {
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut hash = DefaultHasher::new();
                (key, &tip).hash(&mut hash);
                let id = hash.finish();
                if !out.iter().any(|v| v.id == id) {
                    let pid = node.CachedProcessId().unwrap_or_default();
                    let exe = (pid > 0).then(|| crate::taskmgr::sys::exe_path(pid as u32)).flatten().unwrap_or_default();
                    out.push(Item { id, tip, exe, icon: None });
                }
            }
        }
        Some(())
    }
}

// A saved picture may supplement a live button, never create a stale one.
fn fill_pictures(items: &mut [Item]) {
    if items.is_empty() { return; }
    let names: Vec<_> = items.iter().map(|i| i.tip.to_lowercase()).collect();
    let mut records = settings::read_settings();
    records.sort_by_key(|r| !r.promoted);
    for r in records {
        let (tip, png) = settings::read_look(&r.key);
        let title = tip.trim().to_lowercase();
        let app = std::path::Path::new(&r.exe).file_stem().and_then(|p| p.to_str()).unwrap_or("").to_lowercase();
        for (item, name) in items.iter_mut().zip(&names) {
            if item.icon.is_none() && (*name == title || (title.len() >= 4 && name.starts_with(&title))
                || (app.len() >= 3 && name.starts_with(&app))) {
                item.exe.clone_from(&r.exe);
                item.icon = png.as_deref().and_then(held::icon_from_png);
            }
        }
        if items.iter().all(|i| i.icon.is_some()) { break; }
    }
}
