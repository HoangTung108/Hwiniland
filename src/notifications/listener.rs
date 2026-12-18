//! Reads the notifications Windows holds (needs package identity: see
//! setup/identity.rs). Runs on its own thread; the UI gets the
//! full list as `AppEvent::Notifications` whenever it changes.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};
use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

use super::store::NotifItem;
use crate::events::{AppEvent, EventSender};
use crate::log;

/// Fallback poll period when Windows won't send change events to this app.
const POLL_MS: u64 = 15000;
const EVENT_WATCHDOG_MS: u64 = 60000;
/// 100 ns ticks between 1601-01-01 and 1970-01-01.
const EPOCH_DIFF_TICKS: i64 = 116_444_736_000_000_000;

/// Whether this process runs with a package identity (the sparse package).
pub fn has_package_identity() -> bool {
    let mut len = 0u32;
    unsafe { GetCurrentPackageFullName(&mut len, None) == ERROR_INSUFFICIENT_BUFFER }
}

/// A WinRT `DateTime` (100 ns since 1601) as Unix milliseconds.
pub fn winrt_time_to_unix_ms(universal: i64) -> i64 {
    (universal - EPOCH_DIFF_TICKS) / 10_000
}

/// A toast's text lines as (title, body): the first line, then the rest.
pub fn split_text(lines: &[String]) -> (String, String) {
    let mut it = lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty());
    let title = it.next().unwrap_or_default().to_string();
    let body = it.collect::<Vec<_>>().join("\n");
    (title, body)
}

enum Cmd {
    /// Island visible and not paused (poll) or not (sleep).
    Active(bool),
    Refresh,
    Dismiss(u32),
    DismissAll,
    /// The tab was switched off. Windows' change events hold a sender too, so
    /// the channel doesn't end by itself.
    Stop,
}

/// Handle to the listener thread; dropping it stops the thread.
pub struct Listener {
    cmd: Sender<Cmd>,
}

impl Listener {
    pub fn start(tx: EventSender) -> Listener {
        let (cmd, rx) = channel();
        let refresh = cmd.clone();
        let spawned = std::thread::Builder::new().name("notifications".into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            if let Err(e) = run(&tx, &rx, refresh) {
                log::debug(&format!("notifications listener stopped: {e}"));
                tx.send(AppEvent::NotificationAccess(false));
            }
        });
        if let Err(e) = spawned {
            log::debug(&format!("notifications thread failed to start: {e}"));
        }
        Listener { cmd }
    }

    pub fn set_active(&self, on: bool) {
        let _ = self.cmd.send(Cmd::Active(on));
    }

    pub fn refresh(&self) {
        let _ = self.cmd.send(Cmd::Refresh);
    }

    pub fn dismiss(&self, id: u32) {
        let _ = self.cmd.send(Cmd::Dismiss(id));
    }

    pub fn dismiss_all(&self) {
        let _ = self.cmd.send(Cmd::DismissAll);
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.cmd.send(Cmd::Stop);
    }
}

fn run(tx: &EventSender, rx: &Receiver<Cmd>, refresh: Sender<Cmd>) -> windows::core::Result<()> {
    // Retry only on explicit refresh/activation, not a busy loop.
    let l = loop {
        let attempt = (|| -> windows::core::Result<Option<UserNotificationListener>> {
            let l = UserNotificationListener::Current()?;
            let status = l.GetAccessStatus()?;
            let status = if status == UserNotificationListenerAccessStatus::Unspecified {
                l.RequestAccessAsync()?.join()?
            } else { status };
            Ok((status == UserNotificationListenerAccessStatus::Allowed).then_some(l))
        })();
        match attempt {
            Ok(Some(l)) => break l,
            Ok(None) => log::debug("notifications: Windows access not granted"),
            Err(e) => log::debug(&format!("notifications: access failed: {e}; package identity: {}", has_package_identity())),
        }
        tx.send(AppEvent::NotificationAccess(false));
        loop {
            match next(rx, None) {
                None => return Ok(()),
                Some(Cmd::Refresh) | Some(Cmd::Active(true)) => break,
                _ => {}
            }
        }
    };
    tx.send(AppEvent::NotificationAccess(true));
    // Change events are the cheap path; many desktop apps don't get them,
    // so fall back to polling while the island is on screen.
    let handler = TypedEventHandler::new(move |_, _| {
        let _ = refresh.send(Cmd::Refresh);
        Ok(())
    });
    let events = l.NotificationChanged(&handler).ok();
    serve(&l, tx, rx, events.is_some());
    if let Some(token) = events {
        let _ = l.RemoveNotificationChanged(token);
    }
    Ok(())
}

/// Keeps the UI's list up to date until the handle is dropped.
fn serve(l: &UserNotificationListener, tx: &EventSender, rx: &Receiver<Cmd>, events: bool) {
    log::debug(&format!("notifications: change events {}", if events { "on" } else { "off, polling" }));
    let mut active = true;
    let mut last = None;
    let mut access_ok = true;
    let mut send = |l: &UserNotificationListener| {
        if l.GetAccessStatus().ok() != Some(UserNotificationListenerAccessStatus::Allowed) {
            if access_ok { tx.send(AppEvent::NotificationAccess(false)); }
            access_ok = false;
            last = None;
            return;
        }
        match read_all(l) {
        Ok(items) => {
            let h = digest(&items);
            if !access_ok { tx.send(AppEvent::NotificationAccess(true)); }
            access_ok = true;
            if Some(h) != last {
                last = Some(h);
                tx.send(AppEvent::Notifications(items));
            }
        }
        Err(e) => {
            if access_ok { tx.send(AppEvent::NotificationAccess(false)); }
            access_ok = false;
            last = None;
            log::debug(&format!("notifications read failed: {e}"));
        }
        }
    };
    send(l);
    while let Some(cmd) = next(rx, active.then_some(Duration::from_millis(if events { EVENT_WATCHDOG_MS } else { POLL_MS }))) {
        match cmd {
            Cmd::Active(on) => {
                if active == on {
                    continue;
                }
                active = on;
                if !on {
                    continue;
                }
            }
            Cmd::Dismiss(id) => {
                if let Err(e) = l.RemoveNotification(id) {
                    log::debug(&format!("dismiss failed: {e}"));
                }
            }
            Cmd::DismissAll => {
                if let Err(e) = l.ClearNotifications() {
                    log::debug(&format!("dismiss all failed: {e}"));
                }
            }
            Cmd::Refresh | Cmd::Stop => {}
        }
        send(l);
    }
}

/// What to do next: look again when `wait` is over, or nothing more.
fn next(rx: &Receiver<Cmd>, wait: Option<Duration>) -> Option<Cmd> {
    let got = match wait {
        Some(w) => rx.recv_timeout(w),
        None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
    };
    match got {
        Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => None,
        Ok(c) => Some(c),
        Err(RecvTimeoutError::Timeout) => Some(Cmd::Refresh),
    }
}

fn read_all(l: &UserNotificationListener) -> windows::core::Result<Vec<NotifItem>> {
    let list = l.GetNotificationsAsync(NotificationKinds::Toast)?.join()?;
    let mut out = Vec::new();
    for n in list {
        match to_item(&n) {
            Ok(i) => out.push(i),
            Err(e) => log::debug(&format!("notification skipped: {e}")),
        }
    }
    out.sort_by(|a, b| b.at_ms.cmp(&a.at_ms).then(b.id.cmp(&a.id)));
    out.truncate(128);
    Ok(out)
}

fn to_item(n: &UserNotification) -> windows::core::Result<NotifItem> {
    let info = n.AppInfo()?;
    let app = info.DisplayInfo().and_then(|d| d.DisplayName()).map(|s| s.to_string_lossy()).unwrap_or_default();
    let aumid = info.AppUserModelId().map(|s| s.to_string_lossy()).unwrap_or_default();
    let lines: Vec<String> = n
        .Notification()?
        .Visual()?
        .GetBinding(&KnownNotificationBindings::ToastGeneric()?)
        .and_then(|b| b.GetTextElements())
        .map(|els| els.into_iter().filter_map(|t| t.Text().ok()).map(|s| s.to_string_lossy()).collect())
        .unwrap_or_default();
    let (title, body) = split_text(&lines);
    let app = source_label(app, &aumid);
    let at_ms = winrt_time_to_unix_ms(n.CreationTime()?.universal_time);
    Ok(NotifItem { id: n.Id()?, aumid, app, title, body, at_ms })
}

// Browser web push arrives as a Windows toast, often under a browser or PWA
// AUMID. Preserve the supplied display name (including installed web apps).
fn source_label(app: String, aumid: &str) -> String {
    if !app.trim().is_empty() { return app; }
    let id = aumid.to_ascii_lowercase();
    let browser = [("chrome", "Google Chrome"), ("microsoftedge", "Microsoft Edge"),
        ("msedge", "Microsoft Edge"), ("firefox", "Firefox"), ("brave", "Brave"),
        ("vivaldi", "Vivaldi"), ("opera", "Opera")];
    for (prefix, label) in browser {
        if id == prefix || id.starts_with(&format!("{prefix}.")) || id.starts_with(&format!("{prefix}_")) {
            return label.to_owned();
        }
    }
    aumid.to_owned()
}

fn digest(items: &[NotifItem]) -> u64 {
    let mut h = DefaultHasher::new();
    for i in items {
        (i.id, &i.aumid, &i.title, &i.body, i.at_ms).hash(&mut h);
    }
    h.finish().max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_toasts_keep_web_app_names_and_have_fallbacks() {
        assert_eq!(source_label("Gmail".into(), "Chrome._crx_abc"), "Gmail");
        assert_eq!(source_label(String::new(), "Chrome._crx_abc"), "Google Chrome");
        assert_eq!(source_label(String::new(), "MSEdge.exe"), "Microsoft Edge");
        assert_eq!(source_label(String::new(), "Firefox-unknown"), "Firefox-unknown");
    }

    #[test]
    fn winrt_time_converts_to_unix_ms() {
        assert_eq!(winrt_time_to_unix_ms(EPOCH_DIFF_TICKS), 0);
        assert_eq!(winrt_time_to_unix_ms(EPOCH_DIFF_TICKS + 15_000), 1);
    }

    #[test]
    fn reading_ends_with_the_handle_although_windows_still_holds_a_sender() {
        let (cmd, rx) = channel();
        let windows = cmd.clone();
        let l = Listener { cmd };
        l.dismiss(7);
        drop(l);
        let soon = Some(Duration::from_millis(1));
        assert!(matches!(next(&rx, soon), Some(Cmd::Dismiss(7))));
        assert!(next(&rx, soon).is_none());
        drop(windows);
    }

    #[test]
    fn first_text_line_is_the_title_rest_is_body() {
        let l = ["  Anna ".to_string(), "".into(), "Lunch?".into(), "At 1".into()];
        assert_eq!(split_text(&l), ("Anna".into(), "Lunch?\nAt 1".into()));
        assert_eq!(split_text(&[]), (String::new(), String::new()));
    }
}
