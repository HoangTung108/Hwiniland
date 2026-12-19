//! The Tools tab: file converter.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};


use super::convert::{self, Kind, Outcome, To};
use super::documents::{self, Engine};
use super::{News, choose, libre};
use crate::config::Rgba;
use crate::controls::system;
use crate::events::AppEvent;
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::popups::PopupKind;
use crate::search::shell::show_in_folder;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const GAP: f32 = 8.0;
const PAD: f32 = 14.0;
const RADIUS: f32 = 16.0;
const HEAD: f32 = 20.0;
const BUTTON_H: f32 = 32.0;
const CHIP_H: f32 = 28.0;
const CHIP_PAD: f32 = 13.0;
const TILE_ALPHA: u8 = 0x12;
const BUTTON_ALPHA: u8 = 0x1C;

const GLYPH_FOLDER: char = '\u{E838}';
const GLYPH_FILES: char = '\u{E896}';
const GLYPH_CLOSE: char = '\u{E711}';
const GLYPH_DONE: char = '\u{E73E}';
pub const GLYPH_TROUBLE: char = '\u{E783}';

#[derive(Clone, Debug, PartialEq)]
pub enum ToolAction {
    /// Pick files to convert.
    Choose,
    Convert(To),
    Cancel,
    /// Show what was made in its folder.
    Show,
    /// Put the files away.
    Clear,
    /// Where to get LibreOffice.
    GetLibre,
}

/// Where the converter is.
#[derive(Default)]
enum Work {
    #[default]
    Empty,
    Ready { kind: Kind, files: Vec<String> },
    Running { job: u64, to: To, part: f32, kind: Kind, files: Vec<String>, stop: Arc<AtomicBool> },
    /// At least one file was made.
    Done(Outcome),
}

#[derive(Default)]
pub struct ToolsPanel {
    work: Work,
    /// What can convert the files there are, if they need one.
    engine: Option<Engine>,
    /// Why the last try didn't work.
    trouble: Option<String>,
    jobs: u64,
    popups: Vec<PopupKind>,
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

fn file_name(path: &str) -> String {
    Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// "holiday.png", or "4 pictures".
fn called(kind: Kind, files: &[String]) -> String {
    match (files, kind) {
        ([one], _) => file_name(one),
        (many, Kind::Picture) => trf("{} pictures", &[&many.len()]),
        (many, Kind::Sound) => trf("{} sound files", &[&many.len()]),
        (many, Kind::Video) => trf("{} videos", &[&many.len()]),
        (many, Kind::Document) => trf("{} documents", &[&many.len()]),
        (many, Kind::Pdf) => trf("{} PDFs", &[&many.len()]),
        (many, Kind::Sheet) => trf("{} spreadsheets", &[&many.len()]),
        (many, Kind::Slides) => trf("{} presentations", &[&many.len()]),
    }
}

/// "Saved as holiday.jpg", or "4 files saved".
fn made_text(made: &[String]) -> String {
    match made {
        [one] => trf("Saved as {}", &[&file_name(one)]),
        many => trf("{} files saved", &[&many.len()]),
    }
}

/// What to say below it: which weren't converted, if any.
fn rest_text(o: &Outcome) -> String {
    match o.failed.as_slice() {
        [] if o.stopped => tr("Stopped; the rest wasn't converted").into(),
        [] => tr("Next to the original, which is unchanged").into(),
        [one] => trf("Not converted: {}", &[&file_name(one)]),
        many => trf("Not converted: {} and {} more", &[&file_name(&many[0]), &(many.len() - 1)]),
    }
}

impl ToolsPanel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes new files in, unless it is busy.
    fn take_files(&mut self, files: &[String]) {
        if matches!(self.work, Work::Running { .. }) {
            self.trouble = Some(tr("Wait for this one first").into());
            return;
        }
        match convert::together(files) {
            Some((kind, files)) => {
                self.engine = documents::engine(kind);
                self.work = Work::Ready { kind, files };
                self.trouble = None;
            }
            None => self.trouble = Some(tr("That kind of file can't be converted").into()),
        }
    }

    fn start(&mut self, to: To, ctx: &Ctx) {
        let (kind, files) = match std::mem::take(&mut self.work) {
            Work::Ready { kind, files } => (kind, files),
            other => {
                self.work = other;
                return;
            }
        };
        self.jobs += 1;
        self.trouble = None;
        let stop = convert::start(self.jobs, files.clone(), kind, to, ctx.tx.clone());
        self.work = Work::Running { job: self.jobs, to, part: 0.0, kind, files, stop };
    }

    fn on_progress(&mut self, of: u64, now: f32) -> bool {
        match &mut self.work {
            Work::Running { job, part, .. } if *job == of => {
                *part = now;
                true
            }
            _ => false,
        }
    }

    fn on_converted(&mut self, of: u64, o: &Outcome) -> bool {
        if !matches!(&self.work, Work::Running { job, .. } if *job == of) {
            return false;
        }
        let Work::Running { kind, files, .. } = std::mem::take(&mut self.work) else { return false };
        let note = |glyph, title: &str, detail| PopupKind::Note { glyph, title: title.into(), detail };
        self.trouble = None;
        if !o.made.is_empty() {
            let title = if o.failed.is_empty() { tr("Converted") } else { tr("Not all converted") };
            self.popups.push(note(GLYPH_DONE, title, made_text(&o.made)));
            self.work = Work::Done(o.clone());
            return true;
        }
        // Another format may still work. Stopped by hand: no words.
        self.work = Work::Ready { kind, files };
        if !o.stopped {
            self.popups.push(note(GLYPH_TROUBLE, tr("Not converted"), o.why.clone()));
            self.trouble = Some(o.why.clone());
        }
        true
    }

    fn draw_convert(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        head(p, r, tr("Convert files"));
        let all = r.inset(PAD);
        let inner = RectF { y: all.y + HEAD + 8.0, h: all.h - HEAD - 8.0, ..all };
        let name = TextStyle { size: 13.0, weight: 600, color: theme.text, ..TextStyle::default() };
        let soft = TextStyle { size: 12.0, color: theme.subtext, ..TextStyle::default() };
        let line = |n: f32| RectF { y: inner.y + n, h: 18.0, ..inner };
        let foot = RectF { y: inner.y + inner.h - BUTTON_H, h: BUTTON_H, ..inner };
        let trouble = self.trouble.as_deref();
        match &self.work {
            Work::Empty => {
                let body = (inner.h - BUTTON_H - GAP).max(0.0);
                let offset = ((body - 52.0) / 2.0).max(0.0);
                p.icon(GLYPH_FILES, RectF { y: inner.y + offset, h: 30.0, ..inner }, 20.0, theme.subtext);
                let mid = TextStyle { align: Align::Center, ..soft };
                p.text(trouble.unwrap_or(tr("Drop pictures, videos or documents here")), line(offset + 34.0), &mid);
                let label = tr("Choose files");
                let w = fit(p, label, 124.0).min(foot.w);
                button(p, RectF { x: foot.x + (foot.w - w) / 2.0, w, ..foot }, None, label, ToolAction::Choose, hits);
            }
            Work::Ready { kind, files } => {
                corner(p, r, GLYPH_CLOSE, 11.0, ToolAction::Clear, hits);
                p.text(&called(*kind, files), line(0.0), &name);
                let missing = kind.is_document() && self.engine.is_none();
                let hint = match kind {
                    Kind::Pdf if missing => tr("Into Word it needs Office or LibreOffice"),
                    _ if missing => tr("Needs Office or LibreOffice (free)"),
                    Kind::Picture if files.len() > 1 => tr("Make them… (one PDF for all)"),
                    _ => tr("Make it…"),
                };
                p.text(trouble.unwrap_or(hint), line(20.0), &soft);
                let offers = convert::offers(*kind, files, self.engine);
                let count = offers.len() + missing as usize;
                let cols = ((inner.w + GAP) / 94.0).floor().max(1.0) as usize;
                let cols = cols.min(count.max(1));
                let rows = count.max(1).div_ceil(cols);
                let room = (inner.h - 44.0).max(0.0);
                let height = (rows as f32 * CHIP_H + (rows - 1) as f32 * GAP).min(room);
                let grid = RectF { y: inner.y + 44.0, h: height, ..inner };
                for (i, (label, action)) in offers.into_iter().map(|to| (to.label(), ToolAction::Convert(to)))
                    .chain(missing.then_some((tr("Get LibreOffice"), ToolAction::GetLibre))).enumerate() {
                    let cell = crate::layout::grid_cell(grid, cols, rows, i, GAP);
                    if cell.w > 1.0 && cell.h > 1.0 { button(p, cell, None, label, action, hits); }
                }
            }
            Work::Running { to, part, kind, files, .. } => {
                p.text(&called(*kind, files), line(0.0), &name);
                let how_far = trf("To {}  ·  {}%", &[&to.label(), &((part * 100.0) as u32)]);
                p.text(trouble.unwrap_or(&how_far), line(20.0), &soft);
                p.progress(RectF { y: inner.y + 50.0, h: 6.0, ..inner }, *part, theme.accent);
                let label = tr("Cancel");
                button(p, RectF { w: fit(p, label, 86.0).min(foot.w), ..foot }, None, label, ToolAction::Cancel, hits);
            }
            Work::Done(o) => {
                corner(p, r, GLYPH_CLOSE, 11.0, ToolAction::Clear, hits);
                p.text(&made_text(&o.made), line(0.0), &name);
                p.text(trouble.unwrap_or(&rest_text(o)), line(20.0), &soft);
                let w = (foot.w - GAP) / 2.0;
                button(p, RectF { w, ..foot }, Some(GLYPH_FOLDER), tr("Show it"), ToolAction::Show, hits);
                button(p, RectF { x: foot.x + w + GAP, w, ..foot }, None, tr("More files"), ToolAction::Choose, hits);
            }
        }
    }
}

/// A picture in the middle of `r`, whole.
pub fn fitted(px: (u32, u32), r: RectF) -> RectF {
    let (w, h) = (px.0.max(1) as f32, px.1.max(1) as f32);
    let k = (r.w / w).min(r.h / h);
    RectF { x: r.x + (r.w - w * k) / 2.0, y: r.y + (r.h - h * k) / 2.0, w: w * k, h: h * k }
}

/// A button's width for `label`: at least `least`, wider for longer words.
fn fit(p: &Painter, label: &str, least: f32) -> f32 {
    let st = TextStyle { size: 12.5, weight: 600, ..TextStyle::default() };
    (p.text_width(label, &st).ceil() + 2.0 * CHIP_PAD + 8.0).max(least)
}

fn head(p: &mut Painter, r: RectF, title: &str) {
    let theme = p.theme.clone();
    p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
    let st = TextStyle { size: 12.5, weight: 600, color: theme.text, ..TextStyle::default() };
    let inner = r.inset(PAD);
    p.text(title, RectF { w: inner.w - 26.0, h: HEAD, ..inner }, &st);
}

/// A small button in a tile's top right corner.
fn corner(p: &mut Painter, r: RectF, glyph: char, size: f32, a: ToolAction, hits: &mut Vec<HitRegion>) {
    let b = RectF { x: r.x + r.w - PAD - 22.0, y: r.y + PAD - 3.0, w: 26.0, h: 26.0 };
    let color = p.theme.subtext;
    p.icon(glyph, b, size, color);
    hits.push(HitRegion { rect: b, action: Action::Tool(a), drag: false });
}

fn button(p: &mut Painter, r: RectF, glyph: Option<char>, label: &str, a: ToolAction, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    p.round_rect(r, r.h / 2.0, faint(theme.text, BUTTON_ALPHA));
    let st = TextStyle { size: 12.5, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
    match glyph {
        Some(g) => {
            let w = p.text_width(label, &st).ceil() + 1.0;
            let x = r.x + (r.w - w - 22.0) / 2.0;
            p.icon(g, RectF { x, w: 16.0, ..r }, 14.0, theme.text);
            p.text(label, RectF { x: x + 22.0, w, ..r }, &st);
        }
        None => p.text(label, r, &st),
    }
    hits.push(HitRegion { rect: r, action: Action::Tool(a), drag: false });
}

impl Panel for ToolsPanel {
    fn id(&self) -> PanelId {
        PanelId::Tools
    }

    fn on_open(&mut self, _ctx: &mut Ctx) {
        // An Office may have come since.
        if let Work::Ready { kind, .. } = &self.work {
            self.engine = documents::engine(*kind);
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.trouble = None;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        self.draw_convert(p, area, hits);
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Tool(a) = a else { return false };
        match a {
            ToolAction::Choose => choose::choose(ctx.tx.clone()),
            ToolAction::Convert(to) => self.start(*to, ctx),
            ToolAction::Cancel => {
                if let Work::Running { stop, .. } = &self.work {
                    stop.store(true, Ordering::Relaxed);
                }
            }
            ToolAction::Show => {
                if let Work::Done(o) = &self.work {
                    if let Some(f) = o.made.first() {
                        show_in_folder(f);
                    }
                }
            }
            ToolAction::GetLibre => system::open(libre::SITE),
            ToolAction::Clear => {
                self.work = Work::Empty;
                self.trouble = None;
            }
        }
        true
    }

    fn on_event(&mut self, e: &AppEvent, _ctx: &mut Ctx) -> bool {
        let AppEvent::Tool(news) = e else { return false };
        match news {
            News::DragIn => false,
            News::Files(files) => {
                self.take_files(files);
                true
            }
            News::Progress { job, part } => self.on_progress(*job, *part),
            News::Converted { job, outcome } => self.on_converted(*job, outcome),
        }
    }

    fn take_popups(&mut self) -> Vec<PopupKind> {
        std::mem::take(&mut self.popups)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn running() -> ToolsPanel {
        let work = Work::Running { job: 4, to: To::Mp3, part: 0.0, kind: Kind::Sound, files: s(&["D:\\a.wav"]), stop: Arc::default() };
        ToolsPanel { work, ..ToolsPanel::new() }
    }

    #[test]
    fn files_are_taken_in_only_when_they_can_be_converted() {
        let mut t = ToolsPanel::new();
        t.take_files(&s(&["D:\\a.zip"]));
        assert!(matches!(t.work, Work::Empty) && t.trouble.is_some());
        t.take_files(&s(&["D:\\a.png", "D:\\b.png"]));
        assert!(matches!(&t.work, Work::Ready { kind: Kind::Picture, files } if files.len() == 2) && t.trouble.is_none());
        // A running job isn't lost to a new drop.
        let mut t = running();
        t.take_files(&s(&["D:\\b.png"]));
        assert!(matches!(t.work, Work::Running { .. }));
    }

    #[test]
    fn a_finished_job_shows_its_file_and_an_old_one_changes_nothing() {
        let mut t = running();
        assert!(!t.on_progress(3, 0.9) && t.on_progress(4, 0.5));
        assert!(!t.on_converted(3, &Outcome { made: s(&["D:\\x.mp3"]), ..Default::default() }));
        assert!(t.on_converted(4, &Outcome { made: s(&["D:\\a.mp3"]), ..Default::default() }));
        assert!(matches!(&t.work, Work::Done(o) if made_text(&o.made) == "Saved as a.mp3"));
        assert_eq!(t.popups.len(), 1);
    }

    #[test]
    fn after_a_failure_the_files_are_still_there() {
        let mut t = running();
        t.on_converted(4, &Outcome { failed: s(&["D:\\a.wav"]), why: "no support".into(), ..Default::default() });
        assert!(matches!(t.work, Work::Ready { .. }) && t.trouble.as_deref() == Some("no support"));
        // Stopped by hand: nothing to say.
        let mut t = running();
        t.on_converted(4, &Outcome { stopped: true, ..Default::default() });
        assert!(matches!(t.work, Work::Ready { .. }) && t.trouble.is_none() && t.popups.is_empty());
    }

    #[test]
    fn several_files_are_counted() {
        assert_eq!(called(Kind::Picture, &s(&["D:\\a.png"])), "a.png");
        assert_eq!(called(Kind::Video, &s(&["a.mp4", "b.mp4"])), "2 videos");
        assert_eq!(made_text(&s(&["a", "b", "c"])), "3 files saved");
        let o = |failed: &[&str], stopped| rest_text(&Outcome { made: s(&["a"]), failed: s(failed), stopped, ..Default::default() });
        assert_eq!(o(&["D:\\x.png", "D:\\y.png"], false), "Not converted: x.png and 1 more");
        assert!(o(&[], true).starts_with("Stopped"));
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_tools() {
        let mut t = ToolsPanel { engine: Some(Engine::Office), ..ToolsPanel::new() };
        t.work = Work::Ready { kind: Kind::Document, files: s(&["D:\\Trip\\Holiday plan.docx"]) };
        use crate::ui::painter::shot;
        shot::tab(PanelId::Tools, |p, area, hits| {
            t.draw(p, area, hits);
        });
    }
}
