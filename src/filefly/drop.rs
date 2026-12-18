//! Files dragged onto the open island: for the fly, or to be converted.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use windows::Win32::Foundation::{HWND, POINTL};
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, RegisterDragDrop};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::core::{Ref, Result, implement};

use super::News;
use crate::clipboard::dragout;
use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::taskbar::drop::dropped_files;
use crate::tools;
use crate::tools::convert::kind_of;

/// Which of the two tabs that take files there are.
static FLY: AtomicBool = AtomicBool::new(false);
static VAULT_ARMED: AtomicBool = AtomicBool::new(false);
pub(super) fn arm_vault(armed: bool) { VAULT_ARMED.store(armed, Ordering::Relaxed); }
static TOOLS: AtomicBool = AtomicBool::new(false);

pub fn set_tabs(fly: bool, tools: bool) {
    FLY.store(fly, Ordering::Relaxed);
    TOOLS.store(tools, Ordering::Relaxed);
}

#[implement(IDropTarget)]
struct Target {
    tx: EventSender,
    /// What is dragged can be used, and converted.
    good: AtomicBool,
    convert: AtomicBool,
    x: AtomicI32,
    y: AtomicI32,
}

fn accepts(fly: bool, convert: bool, count: usize) -> bool {
    convert || (fly && count > 0 && count <= 64)
}

/// The files stay where they are: never a move.
fn taken(allowed: DROPEFFECT) -> DROPEFFECT {
    if allowed.0 & DROPEFFECT_COPY.0 != 0 { DROPEFFECT_COPY } else { DROPEFFECT(allowed.0 & DROPEFFECT_LINK.0) }
}

impl Target_Impl {
    fn set(&self, effect: *mut DROPEFFECT) {
        // SAFETY: OLE passes a valid effect for the call (checked anyway).
        if let Some(e) = unsafe { effect.as_mut() } {
            *e = if self.good.load(Ordering::Relaxed) { taken(*e) } else { DROPEFFECT_NONE };
        }
    }

    /// Says where it is, when it has moved (OLE asks all the time).
    fn over(&self, pt: &POINTL, first: bool) {
        let x = self.x.swap(pt.x, Ordering::Relaxed);
        let y = self.y.swap(pt.y, Ordering::Relaxed);
        let moved = first || (x, y) != (pt.x, pt.y);
        if moved && self.good.load(Ordering::Relaxed) && FLY.load(Ordering::Relaxed) && !self.convert.load(Ordering::Relaxed) {
            self.tx.send(AppEvent::FileFly(News::Over { x: pt.x, y: pt.y, convert: self.convert.load(Ordering::Relaxed) }));
        }
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        // Our own drags (a clipboard card, a file of the fly) start over the island.
        let files = if dragout::running() { Vec::new() } else { data.as_ref().map(dropped_files).unwrap_or_default() };
        let convert = !FLY.load(Ordering::Relaxed) && !VAULT_ARMED.load(Ordering::Relaxed) && TOOLS.load(Ordering::Relaxed) && files.iter().any(|f| kind_of(f).is_some());
        let fly = FLY.load(Ordering::Relaxed);
        self.convert.store(convert, Ordering::Relaxed);
        self.good.store(accepts(fly, convert, files.len()), Ordering::Relaxed);
        if convert {
            self.tx.send(AppEvent::Tool(tools::News::DragIn));
        }
        self.over(pt, true);
        self.set(effect);
        Ok(())
    }

    fn DragOver(&self, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.over(pt, false);
        self.set(effect);
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.tx.send(AppEvent::FileFly(News::Left));
        Ok(())
    }

    fn Drop(&self, data: Ref<IDataObject>, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.set(effect);
        if !self.good.load(Ordering::Relaxed) {
            return Ok(());
        }
        let files = data.as_ref().map(dropped_files).unwrap_or_default();
        if !accepts(FLY.load(Ordering::Relaxed), self.convert.load(Ordering::Relaxed), files.len()) {
            if let Some(e) = unsafe { effect.as_mut() } { *e = DROPEFFECT_NONE; }
            return Ok(());
        }
        self.tx.send(if FLY.load(Ordering::Relaxed) && !self.convert.load(Ordering::Relaxed) {
            AppEvent::FileFly(News::Dropped { files, x: pt.x, y: pt.y, convert: self.convert.load(Ordering::Relaxed) })
        } else {
            AppEvent::Tool(tools::News::Files(files))
        });
        Ok(())
    }
}

/// Lets the island take files.
pub fn accept(hwnd: HWND, tx: EventSender) {
    let (good, convert) = (AtomicBool::new(false), AtomicBool::new(false));
    let target: IDropTarget = Target { tx, good, convert, x: AtomicI32::new(0), y: AtomicI32::new(0) }.into();
    if let Err(e) = unsafe { RegisterDragDrop(hwnd, &target) } {
        log::debug(&format!("island: no drops: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Ole::DROPEFFECT_MOVE;

    #[test]
    fn vault_accepts_one_non_convertible_file() {
        assert!(accepts(true, false, 1));
        assert!(!accepts(true, false, 0));
        assert!(accepts(true, false, 2));
        assert!(!accepts(true, false, 65));
        assert!(!accepts(false, false, 1));
        assert!(accepts(false, true, 2));
    }

    #[test]
    fn a_dropped_file_is_never_moved() {
        assert_eq!(taken(DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK), DROPEFFECT_COPY);
        assert_eq!(taken(DROPEFFECT_MOVE | DROPEFFECT_LINK), DROPEFFECT_LINK);
        assert_eq!(taken(DROPEFFECT_MOVE), DROPEFFECT_NONE);
    }
}
