//! A tile for every assistant the user keeps (#27).

use super::{Face, Tile, tiles};
use crate::config::Rgba;
use crate::controls::system;
use crate::events::AppEvent;
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::ui::brand::Brands;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const COLUMNS: usize = 7;
const GAP: f32 = 6.0;
const RADIUS: f32 = 16.0;
const TILE_ALPHA: u8 = 0x12;
const LOGO: f32 = 30.0;
const LABEL_H: f32 = 16.0;
/// Between a logo and its name.
const SPACE: f32 = 10.0;

/// A website's tile and an app's until its icon is read.
const GLYPH_SITE: char = '\u{E774}';
const GLYPH_APP: char = '\u{E71D}';

pub struct AiPanel {
    brands: Brands,
    tiles: Vec<Tile>,
}

impl Default for AiPanel {
    fn default() -> Self {
        Self { brands: Brands::default(), tiles: tiles(&Default::default()) }
    }
}

/// Tile number `i` of `n`: up to seven a row, fewer share the width.
fn tile(i: usize, n: usize, area: RectF) -> RectF {
    let cols = n.clamp(1, COLUMNS);
    let rows = n.div_ceil(cols).max(1);
    let w = (area.w - GAP * (cols - 1) as f32) / cols as f32;
    let h = (area.h - GAP * (rows - 1) as f32) / rows as f32;
    RectF { x: area.x + (i % cols) as f32 * (w + GAP), y: area.y + (i / cols) as f32 * (h + GAP), w, h }
}

impl Panel for AiPanel {
    fn id(&self) -> PanelId {
        PanelId::Ai
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.tiles = tiles(&ctx.cfg.ai);
        if self.tiles.iter().any(|t| matches!(t.face, Face::App(_))) {
            crate::ui::app_icons::start(ctx.tx.clone());
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {}

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let name = TextStyle { size: 11.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
        let n = self.tiles.len();
        for (i, t) in self.tiles.iter().enumerate() {
            let r = tile(i, n, area);
            p.round_rect(r, RADIUS, Rgba(theme.text.0, theme.text.1, theme.text.2, TILE_ALPHA));
            let y = r.y + (r.h - LOGO - SPACE - LABEL_H) / 2.0;
            let logo = RectF { x: r.x + (r.w - LOGO) / 2.0, y, w: LOGO, h: LOGO };
            match &t.face {
                Face::Brand(b) => self.brands.draw(p, *b, logo),
                Face::App(source) => match crate::ui::app_icons::get(source) {
                    Some(bmp) => p.scaled_image(&bmp, logo),
                    None => p.icon(GLYPH_APP, logo, 22.0, theme.subtext),
                },
                Face::Site => p.icon(GLYPH_SITE, logo, 22.0, theme.text),
            }
            p.text(&t.name, RectF { y: y + LOGO + SPACE, h: LABEL_H, ..r }, &name);
            hits.push(HitRegion { rect: r, action: Action::Ai(i), drag: false });
        }
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        if let Action::Ai(i) = a
            && let Some(t) = self.tiles.get(*i)
        {
            if super::is_site(&t.target) {
                system::open(&t.target);
            } else if super::opens(&t.target) && !crate::taskbar::pins::invoke_item(&t.target) {
                crate::log::debug("ai: the app did not start");
            }
            ctx.tx.send(AppEvent::CloseIsland);
        }
        false
    }

    fn on_event(&mut self, _e: &AppEvent, _ctx: &mut Ctx) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_assistant_has_a_tile_of_its_own_with_room_for_its_name() {
        let area = RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 };
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("ai", 528, 202, |p| {
            AiPanel::default().draw(p, area, &mut hits);
            let st = TextStyle { size: 11.0, weight: 600, ..TextStyle::default() };
            for l in &super::super::LINKS {
                assert!(p.text_width(l.name, &st) <= tile(0, super::super::LINKS.len(), area).w, "{}", l.name);
                assert!(l.url.starts_with("https://"));
            }
        });
        assert_eq!(hits.len(), super::super::LINKS.len());
        let last = hits.last().unwrap().rect;
        assert!(last.x + last.w <= area.w + 0.01 && last.y + last.h <= area.h + 0.01);
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_ai() {
        crate::ui::painter::shot::tab(PanelId::Ai, |p, area, hits| AiPanel::default().draw(p, area, hits));
    }
}
