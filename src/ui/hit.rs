//! Clickable regions recorded while drawing, and hit testing (pure).

use crate::layout::RectF;
use crate::panels::PanelId;

/// Something the user can do by clicking. Panel tasks add their own variants.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    SelectTab(PanelId),
    OpenAgenda,
    ToggleGameMode,
    OpenTray,
    OpenSystem,
    /// Put the fetched update in place.
    Update,
    Music(crate::music::MusicAction),
    /// While dragging a seek bar: the fraction under the pointer.
    SeekPreview(f32),
    Task(crate::taskmgr::panel::TaskAction),
    Clip(crate::clipboard::panel::ClipAction),
    Notif(crate::notifications::panel::NotifAction),
    Ctl(crate::controls::panel::CtlAction),
    Cal(crate::calendar::panel::CalAction),
    Todo(crate::todo::panel::TodoAction),
    Note(crate::notes::panel::NoteAction),
    Widget(crate::widgets::panel::WidgetAction),
    Search(crate::search::panel::SearchAction),
    Tool(crate::tools::panel::ToolAction),
    FileFly(crate::filefly::panel::FlyAction),
    Time(crate::screentime::panel::TimeAction),
    /// Opens an assistant from the AI tab.
    /// One of the places the empty Music tab offers.
    Listen(usize),
    /// The music panel's volume bar (a drag region).
    VolumeBar,
    /// Set the speaker volume (0..=1), from the volume bar.
    SetVolume(f32),
    /// Mute or unmute the speakers, from the volume bar's icon.
    ToggleMute,
}

/// A clickable rectangle (DIPs, relative to the island content) and what it does.
#[derive(Clone, Debug, PartialEq)]
pub struct HitRegion {
    pub rect: RectF,
    pub action: Action,
    /// The region can start a drag (clipboard drag-out).
    pub drag: bool,
}

impl HitRegion {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let r = self.rect;
        if !r.contains(x, y) { return false; }
        let rounded = matches!(self.action, Action::SelectTab(_) | Action::OpenTray | Action::ToggleGameMode | Action::Update)
            || (r.y < crate::ui::tabs::TAB_ROW_HEIGHT && matches!(self.action, Action::Ctl(crate::controls::panel::CtlAction::TrayIcon(_))));
        if !rounded { return true; }
        let radius = r.h.min(r.w) / 2.0;
        let dx = (x - r.x - r.w / 2.0).abs() - (r.w / 2.0 - radius);
        let dy = (y - r.y - r.h / 2.0).abs() - (r.h / 2.0 - radius);
        dx.max(0.0).powi(2) + dy.max(0.0).powi(2) <= radius * radius
    }
}
/// What a drag on a `drag` region reports at fraction `f` across it;
/// `done` on release. A seek bar previews while moving and seeks on release.
pub fn drag_action(base: &Action, f: f32, done: bool) -> Action {
    use crate::controls::panel::CtlAction;
    match base {
        Action::VolumeBar => Action::SetVolume(f),
        Action::Ctl(CtlAction::Slider(s)) => Action::Ctl(CtlAction::Slide(*s, f, done)),
        _ if done => Action::Music(crate::music::MusicAction::Seek(f)),
        _ => Action::SeekPreview(f),
    }
}

/// What holding and moving a region does instead of its click: dragging
/// something out of the island.
pub fn drag_out(a: &Action) -> Option<Action> {
    use crate::clipboard::panel::ClipAction;
    match a {
        Action::Clip(ClipAction::Copy(id)) => Some(Action::Clip(ClipAction::DragStart(*id))),
        _ => None,
    }
}

/// The region under a point; the last drawn (topmost) wins.
pub fn hit_test(regions: &[HitRegion], x: f32, y: f32) -> Option<&HitRegion> {
    regions.iter().rev().find(|r| r.contains(x, y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::RectF;
    use crate::panels::PanelId;

    #[test]
    fn dragging_the_music_volume_bar_sets_the_volume_not_a_seek() {
        assert_eq!(drag_action(&Action::VolumeBar, 0.4, false), Action::SetVolume(0.4));
        assert_eq!(drag_action(&Action::VolumeBar, 0.7, true), Action::SetVolume(0.7));
    }

    fn region(x: f32, id: PanelId) -> HitRegion {
        HitRegion { rect: RectF { x, y: 0.0, w: 10.0, h: 10.0 }, action: Action::SelectTab(id), drag: false }
    }

    #[test]
    fn toolbar_clicks_follow_the_round_icon() {
        let button = region(0.0, PanelId::Music);
        assert!(button.contains(5.0, 5.0));
        assert!(!button.contains(0.1, 0.1));
        let update = HitRegion { rect: RectF { x: 0.0, y: 0.0, w: 64.0, h: 24.0 }, action: Action::Update, drag: false };
        assert!(update.contains(32.0, 1.0));
        assert!(!update.contains(1.0, 1.0));
    }

    #[test]
    fn hit_test_last_drawn_wins_and_misses_return_none() {
        let regions = [region(0.0, PanelId::Music), region(5.0, PanelId::Clipboard)];
        assert_eq!(hit_test(&regions, 7.0, 5.0).unwrap().action, Action::SelectTab(PanelId::Clipboard));
        assert_eq!(hit_test(&regions, 2.0, 5.0).unwrap().action, Action::SelectTab(PanelId::Music));
        assert!(hit_test(&regions, 50.0, 5.0).is_none());
    }

    #[test]
    fn dragging_a_control_slider_reports_that_slider_not_a_seek() {
        use crate::controls::panel::{CtlAction, Slider};
        let vol = Action::Ctl(CtlAction::Slider(Slider::Volume));
        assert_eq!(drag_action(&vol, 0.4, false), Action::Ctl(CtlAction::Slide(Slider::Volume, 0.4, false)));
        assert_eq!(drag_action(&vol, 0.7, true), Action::Ctl(CtlAction::Slide(Slider::Volume, 0.7, true)));
        let seek = Action::Music(crate::music::MusicAction::Seek(0.0));
        assert_eq!(drag_action(&seek, 0.3, false), Action::SeekPreview(0.3));
        assert_eq!(drag_action(&seek, 0.3, true), Action::Music(crate::music::MusicAction::Seek(0.3)));
    }
}
