//! The row of panel tabs at the top of the expanded island.

use crate::i18n::tr;
use crate::layout::RectF;
use crate::panels::PanelId;
use crate::ui::hit::{Action, HitRegion};
use crate::config::Rgba;
use crate::ui::painter::{Align, Painter, TextStyle};

pub const TAB_ROW_HEIGHT: f32 = 34.0;
const TAB_SIZE: f32 = 32.0;
/// The room between a tab's content and the island's sides and bottom.
const PANEL_INSET: f32 = 12.0;
const TAB_GAP: f32 = 4.0;
/// All toolbar glyphs share a centre line, even in narrow slots.
pub fn toolbar_icon(slot: RectF) -> RectF {
    let d = (slot.w - 2.0).clamp(1.0, 27.0);
    RectF { x: slot.x + (slot.w - d) / 2.0, y: slot.y + (slot.h - d) / 2.0, w: d, h: d }
}

/// Kept free on both sides of the tabs: an arrow to update with fits there.
const SIDE: f32 = 44.0;

const UPDATE_W: f32 = 64.0;
const ARROW_W: f32 = 24.0;
#[derive(Clone, Copy, Default)]
pub struct ToolbarState {
    pub hot: Option<RectF>,
    pub pressed: bool,
}

impl ToolbarState {
    pub fn color(self, rect: RectF, active: bool, idle: Rgba) -> Rgba {
        if self.hot == Some(rect) && self.pressed {
            Rgba(255, 105, 143, 255)
        } else if active || self.hot == Some(rect) {
            Rgba(255, 151, 197, 255)
        } else {
            idle
        }
    }
}

/// Where `tabs` tabs go: the first one's left edge, and how far it is from
/// one to the next. Many move closer together.
fn row(full: RectF, tabs: usize) -> (f32, f32) {
    let n = tabs.max(1) as f32;
    let side = SIDE.min(full.w.max(0.0) * 0.15);
    let step = ((full.w - 2.0 * side).max(0.0) / n).min(TAB_SIZE + TAB_GAP);
    (full.x + (full.w - n * step) / 2.0, step)
}

/// The update button's place right of `tabs` tabs: a word, or only an arrow
/// where there is little room.
fn update_place(full: RectF, tabs: usize, word_w: f32) -> RectF {
    let free = row(full, tabs).0 - full.x - 14.0;
    let wide = word_w.max(UPDATE_W);
    let w = if free >= wide + 4.0 { wide } else { ARROW_W };
    RectF { x: full.x + full.w - 14.0 - w, y: full.y + 3.0, w, h: 24.0 }
}

/// A new version can be put in place.
pub fn draw_update(p: &mut Painter, full: RectF, tabs: usize, hits: &mut Vec<HitRegion>, state: ToolbarState) {
    let st = TextStyle { size: 11.5, weight: 700, color: p.theme.text, align: Align::Center, ..TextStyle::default() };
    let word = tr("Update");
    let r = update_place(full, tabs, p.text_width(word, &st).ceil() + 20.0);
    let st = TextStyle { color: state.color(r, false, st.color), ..st };
    if r.w < UPDATE_W {
        p.icon('\u{E896}', r, 11.0, st.color);
    } else {
        p.text(word, r, &st);
    }
    p.light_as(r, r.h / 2.0);
    hits.push(HitRegion { rect: r, action: Action::Update, drag: false });
}

const SLIDE_MS: u64 = 220;

/// Position in tab slots, so the marker follows the row at any width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Marker {
    slot: f32,
    stretch: f32,
}

impl Marker {
    pub fn offset(self, index: usize) -> f32 {
        let delta = index as f32 - self.slot;
        32.0 * delta / (1.0 + delta.abs())
    }

    fn resting(index: usize) -> Self {
        Self { slot: index as f32, stretch: 0.0 }
    }
}

#[derive(Default)]
pub struct TabSlide {
    slide: Option<(Marker, usize, u64)>,
}

impl TabSlide {
    pub fn start(&mut self, old: usize, new: usize, now: u64) {
        // A second wheel step can arrive before the first one finishes.
        let from = self.frame(now).unwrap_or_else(|| Marker::resting(old));
        self.slide = Some((from, new, now));
    }

    pub fn frame(&mut self, now: u64) -> Option<Marker> {
        let (from, to, start) = self.slide?;
        let elapsed = now.saturating_sub(start);
        if elapsed >= SLIDE_MS {
            self.slide = None;
            return None;
        }
        let t = elapsed as f32 / SLIDE_MS as f32;
        let ease = t * t * t * (10.0 + t * (6.0 * t - 15.0));
        let slot = from.slot + (to as f32 - from.slot) * ease;
        let stretch = (4.0 * t * (1.0 - t)).max(from.stretch * (1.0 - ease));
        Some(Marker { slot, stretch })
    }

    pub fn running(&self) -> bool {
        self.slide.is_some()
    }
}

/// Selected and pointed icons use the same foreground highlight as Game Mode.
pub fn draw_tabs(p: &mut Painter, full: RectF, order: &[PanelId], active: PanelId, state: ToolbarState, hits: &mut Vec<HitRegion>, update: bool) -> RectF {
    let (left, step) = if update { row(full, order.len()) } else {
        let n = order.len().max(1) as f32;
        let step = ((full.w - 24.0).max(0.0) / n).min(TAB_SIZE + TAB_GAP);
        (full.x + (full.w - n * step) / 2.0, step)
    };
    let mut x = left;

    let y = full.y + 1.0;
    let theme = p.theme.clone();
    for &id in order {
        let tile = toolbar_icon(RectF { x, y, w: step, h: 27.0 });
        let color = state.color(tile, id == active, theme.subtext);
        p.icon(id.glyph(), tile, 15.0_f32.min(tile.w * 0.65), color);
        p.light_as(tile, tile.w / 2.0);
        hits.push(HitRegion { rect: tile, action: Action::SelectTab(id), drag: false });
        x += step;
    }
    // The same room at the sides and below (#22).
    RectF { x: full.x + PANEL_INSET, y: full.y + TAB_ROW_HEIGHT + 4.0, w: full.w - 2.0 * PANEL_INSET, h: full.h - TAB_ROW_HEIGHT - 4.0 - PANEL_INSET }
}

/// One wheel notch (Windows' WHEEL_DELTA).
const NOTCH: i32 = 120;

/// Turns wheel and touchpad steps into tab moves: one tab per notch, so a
/// swipe goes as far as the fingers do.
#[derive(Default)]
pub struct TabWheel {
    acc: i32,
}

impl TabWheel {
    /// Adds `delta` (positive: towards the next tab); returns how many tabs
    /// to move.
    pub fn turn(&mut self, delta: i32) -> i32 {
        // Turning back drops what was left of the other way.
        if delta.signum() == -self.acc.signum() {
            self.acc = 0;
        }
        self.acc += delta;
        let steps = self.acc / NOTCH;
        self.acc -= steps * NOTCH;
        steps
    }
}

/// The tab `step` away from `active` among `count`, stopping at the ends.
pub fn step_tab(active: usize, count: usize, step: i32) -> usize {
    (active as i64 + step as i64).clamp(0, count.saturating_sub(1) as i64) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_icons_share_activation_and_press_colors() {
        let icon = RectF { x: 10.0, y: 7.0, w: 26.0, h: 26.0 };
        let idle = Rgba(220, 220, 220, 255);
        let state = ToolbarState::default();
        assert_eq!(state.color(icon, false, idle), idle);
        let hover = ToolbarState { hot: Some(icon), pressed: false };
        assert_eq!(hover.color(icon, false, idle), state.color(icon, true, idle));
        let press = ToolbarState { pressed: true, ..hover };
        assert_ne!(press.color(icon, true, idle), hover.color(icon, true, idle));
    }

    #[test]
    fn toolbar_circles_stay_inside_their_slots() {
        for w in [16.0, 24.0, 28.0, 36.0] {
            let slot = RectF { x: 10.0, y: 7.0, w, h: 27.0 };
            let icon = toolbar_icon(slot);
            assert_eq!(icon.w, icon.h);
            assert!(icon.w < w && icon.h <= slot.h);
            assert_eq!(icon.x + icon.w / 2.0, slot.x + w / 2.0);
            assert_eq!(icon.y + icon.h / 2.0, 20.5);
        }
    }

    #[test]
    fn the_marker_stretches_then_returns_to_rest() {
        let mut slide = TabSlide::default();
        slide.start(1, 5, 100);
        assert_eq!(slide.frame(100), Some(Marker::resting(1)));
        assert_eq!(slide.frame(100 + SLIDE_MS / 2), Some(Marker { slot: 3.0, stretch: 1.0 }));
        assert_eq!(slide.frame(100 + SLIDE_MS), None);
        assert!(!slide.running());
    }

    #[test]
    fn a_quick_reversal_starts_where_the_marker_is() {
        let mut slide = TabSlide::default();
        slide.start(0, 4, 0);
        let now = SLIDE_MS / 2;
        let before = slide.frame(now);
        slide.start(4, 0, now);
        assert_eq!(slide.frame(now), before);
        assert_eq!(slide.frame(now + SLIDE_MS / 2).unwrap().slot, 1.0);
    }

    #[test]
    fn the_update_button_stays_clear_of_the_tabs() {
        let full = |w| RectF { x: 0.0, y: 0.0, w, h: 260.0 };
        for (w, n) in [(560.0, 14), (520.0, 14), (800.0, 14), (520.0, 6), (520.0, 1)] {
            let (x, step) = row(full(w), n);
            let r = update_place(full(w), n, UPDATE_W);
            assert!(r.x >= x + n as f32 * step && r.x + r.w <= w, "{w} {n}");
        }
        assert_eq!(update_place(full(560.0), 6, UPDATE_W).w, UPDATE_W);
    }

    #[test]
    fn many_tabs_move_together_and_few_dont_spread() {
        let full = RectF { x: 10.0, y: 0.0, w: 520.0, h: 260.0 };
        let (x, step) = row(full, 14);
        assert!(step > 28.0 && step < TAB_SIZE && x >= 10.0 + SIDE);
        assert_eq!(row(full, 4).1, TAB_SIZE + TAB_GAP);
    }

    #[test]
    fn one_wheel_notch_moves_one_tab_and_stops_at_the_ends() {
        let mut w = TabWheel::default();
        assert_eq!(w.turn(120), 1);
        assert_eq!(step_tab(0, 5, 1), 1);
        assert_eq!(step_tab(4, 5, 1), 4);
        assert_eq!(step_tab(0, 5, -1), 0);
        assert_eq!(step_tab(3, 5, -1), 2);
    }

    #[test]
    fn a_touchpad_swipe_moves_as_far_as_the_fingers_go() {
        let mut w = TabWheel::default();
        // 750 in small steps: six tabs, as six wheel notches would.
        let moved: i32 = (0..30).map(|_| w.turn(-25)).sum();
        assert_eq!(moved, -6);
        // Turning back starts afresh, without the rest of the last swipe.
        let back: i32 = (0..10).map(|_| w.turn(25)).sum();
        assert_eq!(back, 2);
    }

    #[test]
    fn a_fast_wheel_spin_moves_one_tab_per_notch() {
        let mut w = TabWheel::default();
        let moved: i32 = (0..5).map(|_| w.turn(120)).sum();
        assert_eq!(moved, 5);
        // Windows may join a fast spin's notches into one message.
        assert_eq!(w.turn(360), 3);
        assert_eq!(w.turn(-120), -1);
        // A wheel notch right after a touchpad swipe still counts.
        let mut w = TabWheel::default();
        let _: i32 = (0..8).map(|_| w.turn(25)).sum();
        assert_eq!(w.turn(120), 1);
    }

    #[test]
    fn a_small_nudge_moves_no_tab() {
        let mut w = TabWheel::default();
        assert_eq!(w.turn(40) + w.turn(40), 0);
    }
}
