//! Explicit LocalSend companion integration. Never launches a service on startup.
use crate::config::Rgba;
use crate::events::AppEvent;
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

#[derive(Clone, Debug, PartialEq)]
pub enum FlyAction { Open, Install, Vault, Restore }

#[derive(Default)]
pub struct FlyPanel { status: &'static str, mode: Option<bool>, busy: bool }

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
    fn on_close(&mut self, _: &mut Ctx) { self.status = ""; self.mode = None; super::drop::arm_vault(false); }
    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let style = TextStyle { size: 13.0, color: theme.text, align: Align::Center, ..TextStyle::default() };
        p.push_clip(area);
        p.round_rect(area, 14.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 12));
        p.icon('\u{E72D}', RectF { y: area.y+6.0, h: 32.0, ..area }, 25.0, theme.accent);
        p.text("File Fly", RectF { y: area.y+30.0, h: 22.0, ..area }, &TextStyle { size: 16.0, weight: 600, ..style.clone() });
        p.text("LocalSend companion · iPhone / Mac / PC", RectF { y: area.y+53.0, h: 20.0, ..area }, &style);
        p.text("AirDrop unavailable here · Verify receiver in LocalSend.", RectF { y: area.y+73.0, h: 20.0, ..area }, &TextStyle { size: 11.0, color: theme.subtext, ..style.clone() });
        let w = ((area.w-24.0)/2.0).min(190.0).max(0.0);
        for (i, (label, action)) in [("Open LocalSend", FlyAction::Open), ("Get LocalSend", FlyAction::Install), ("Encrypt file", FlyAction::Vault), ("Restore file", FlyAction::Restore)].into_iter().enumerate() {
            let r = RectF { x: area.x+area.w/2.0-w-4.0+(i%2) as f32*(w+8.0), y: area.y+96.0+(i/2) as f32*34.0, w, h: 30.0 };
            if r.y+r.h <= area.y+area.h {
                p.round_rect(r, 8.0, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 42));
                p.text(label, r, &style);
                hits.push(HitRegion { rect: r, action: Action::FileFly(action), drag: false });
            }
        }
        p.text(self.status, RectF { y: area.y+162.0, h: 24.0, ..area }, &TextStyle { size: 11.0, color: theme.subtext, ..style });
        p.pop_clip();
    }
    fn on_action(&mut self, a: &Action, _: &mut Ctx) -> bool {
        match a {
            Action::FileFly(FlyAction::Open) => {
                self.status = match companion() {
                    Some(path) => match std::process::Command::new(path).spawn() {
                        Ok(_) => "Select files or receive in LocalSend.",
                        Err(_) => "Could not start LocalSend.",
                    },
                    None => "LocalSend not found. Install it first.",
                };
            }
            Action::FileFly(FlyAction::Install) => crate::controls::system::open("https://localsend.org/download"),
            Action::FileFly(FlyAction::Vault | FlyAction::Restore) => {
                if !self.busy { self.mode = Some(matches!(a, Action::FileFly(FlyAction::Restore))); super::drop::arm_vault(true); self.status = "Drop one file onto File Fly."; }
            }
            _ => return false,
        }
        true
    }
    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::FileFly(super::News::Dropped { files, convert: true, .. }) => {
                ctx.tx.send(AppEvent::Tool(crate::tools::News::Files(files.clone())));
                true
            }
            AppEvent::FileFly(super::News::VaultDone(ok)) => { self.busy=false; self.status=if *ok { "Completed. Original retained." } else { "Vault failed. Check disk, output and account." }; true }
            AppEvent::FileFly(super::News::Dropped { files, .. }) => {
                if self.busy { return true; }
                if let Some(restore)=self.mode.take() {
                    super::drop::arm_vault(false);
                    if files.len()!=1 { self.status="Select exactly one file."; return true; }
                    let path=std::path::PathBuf::from(&files[0]); let tx=ctx.tx.clone();
                    self.busy=true; self.status="Processing file...";
                    if std::thread::Builder::new().stack_size(256*1024).spawn(move || {
                        let ok=super::vault::process(&path,restore).is_ok(); tx.send(AppEvent::FileFly(super::News::VaultDone(ok)));
                    }).is_err() { self.busy=false; self.status="Could not start vault worker."; }
                } else { self.status = "Choose Encrypt or Restore before dropping a file."; }
                true
            }
            _ => false,
        }
    }
}
