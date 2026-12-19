//! Minimal File Fly drop surface: drag files in, then choose a recipient in
//! the installed LocalSend companion. No extra buttons or intermediate steps.
use crate::config::Rgba;
use crate::events::AppEvent;
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::ui::hit::HitRegion;
use crate::ui::painter::{Align, Painter, TextStyle};

#[derive(Clone, Debug, PartialEq)]
pub enum FlyAction { Open, Install, Vault, Restore }

#[derive(Default)]
pub struct FlyPanel {
    status: &'static str,
}

impl FlyPanel { pub fn new() -> Self { Self::default() } }

fn companion() -> Option<std::path::PathBuf> {
    // Only known installation directories; never search the current directory or PATH.
    ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"].iter()
        .filter_map(|v| std::env::var_os(v))
        .flat_map(|base| {
            let base = std::path::PathBuf::from(base);
            [base.join("LocalSend").join("localsend_app.exe"),
             base.join("Programs").join("LocalSend").join("localsend_app.exe")]
        }).find(|p| p.is_file())
}

impl Panel for FlyPanel {
    fn id(&self) -> PanelId { PanelId::FileFly }
    fn on_open(&mut self, _: &mut Ctx) {}
    fn on_close(&mut self, _: &mut Ctx) { self.status = ""; }

    fn draw(&mut self, p: &mut Painter, area: RectF, _hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let center = TextStyle { size: 13.0, color: theme.text, align: Align::Center, ..TextStyle::default() };
        let small = TextStyle { size: 11.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
        p.push_clip(area);
        p.round_rect(area, 14.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 12));

        // One large drop target, matching the former File Shelf interaction.
        let inset = 12.0_f32.min(area.w.max(0.0) * 0.04);
        let drop = RectF {
            x: area.x + inset,
            y: area.y + inset,
            w: (area.w - inset * 2.0).max(0.0),
            h: (area.h - inset * 2.0).max(0.0),
        };
        p.round_rect(drop, 12.0, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 22));
        p.round_rect_stroke(drop.inset(0.75), 11.0, 1.0, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 105));
        let status_h = if self.status.is_empty() { 0.0 } else { 26.0 };
        let available = (drop.h - status_h - 12.0).max(0.0);
        let scale = (available / 104.0).clamp(0.0, 1.0);
        let group_h = 104.0 * scale;
        let y = drop.y + 6.0 + (available - group_h) / 2.0;
        let line = |dy: f32, h: f32| RectF { y: y + dy * scale, h: h * scale, ..drop };
        p.icon('\u{E898}', line(0.0, 34.0), 27.0 * scale, theme.accent);
        p.text("Drop files here", line(36.0, 23.0), &TextStyle { size: 16.0, weight: 600, ..center.clone() });
        p.text("Drag photos, videos or folders to send", line(60.0, 20.0), &center);
        p.text("Choose the receiving device when prompted", line(82.0, 18.0), &small);
        if !self.status.is_empty() {
            p.text(self.status, RectF { y: drop.y + (drop.h - 25.0).max(0.0), h: 18.0, ..drop }, &small);
        }
        p.pop_clip();
    }

    // Kept for compatibility with existing saved hit/action references; the
    // simplified panel deliberately draws no buttons.
    fn on_action(&mut self, _: &crate::ui::hit::Action, _: &mut Ctx) -> bool { false }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::FileFly(super::News::Dropped { files, convert: true, .. }) => {
                // Preserve the existing file-conversion route when it is used.
                ctx.tx.send(AppEvent::Tool(crate::tools::News::Files(files.clone())));
                true
            }
            AppEvent::FileFly(super::News::Dropped { files, .. }) => {
                if files.is_empty() { return true; }
                self.status = match companion() {
                    Some(path) => match std::process::Command::new(path).args(files).spawn() {
                        Ok(_) => "Files handed to LocalSend. Choose the recipient.",
                        Err(_) => "Could not start LocalSend.",
                    },
                    None => "LocalSend is required for cross-device transfer.",
                };
                true
            }
            _ => false,
        }
    }
}
