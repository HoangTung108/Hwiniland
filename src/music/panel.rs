//! The music panel: art, title, artist, seek bar and transport buttons, plus
//! the closed island's live activity (art + equaliser) while playing.

use crate::i18n::tr;
use std::collections::VecDeque;
use std::sync::Arc;

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::SystemInformation::GetTickCount64;

use super::lyrics::{LyricLine, TrackQuery, current_line, fetch};
use super::session::MusicService;
use super::timeline::{estimate_position, steady_position};
use super::{MediaSnapshot, MusicAction, empty};
use crate::config::Rgba;
use crate::controls::audio::{AppVolume, Audio};
use crate::events::{AppEvent, EventSender};
use crate::layout::RectF;
use crate::log;
use crate::panels::{Ctx, Live, Panel, PanelId};
use crate::render::image::{decode_pixels, upload_pbgra};
use crate::ui::brand::Brands;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

/// Original thumbnail plus a single cached, premultiplied cover for the large view.
const ART_DECODE_PX: u32 = 640;
const COVER_W: u32 = 600;
const COVER_H: u32 = 480;
const COVER_ASPECT: f32 = COVER_W as f32 / COVER_H as f32;
const GLYPH_MUSIC: char = '\u{E8D6}';
const FRAME_MS: u32 = crate::ui::ANIMATION_FRAME_MS;
const PRESS_MS: u64 = 260;
const BUTTON_R: f32 = 22.0;
const CHIP_H: f32 = 18.0;
const CHIP_PAD: f32 = 7.0;
const NO_LYRICS: &str = k!("No lyrics for this track");

fn is_netflix(s: &MediaSnapshot) -> bool {
    let title = s.title.to_ascii_lowercase();
    let app = s.app_id.to_ascii_lowercase();
    title.contains("netflix") || app.contains("netflix")
}

/// Sharp Netflix identity mark used when a browser session has no thumbnail.
/// Chrome's icon is deliberately not used for a Netflix session.
fn draw_netflix_mark(p: &mut Painter, r: RectF) {
    let card = r.inset(r.w.min(r.h) * 0.16);
    p.round_rect(card, card.w.min(card.h) * 0.12, Rgba(0x08, 0x08, 0x0A, 0xFF));
    let h = card.h * 0.34;
    let w = h * 0.62;
    let x = card.x + (card.w - w) / 2.0;
    let y = card.y + (card.h - h) / 2.0;
    let red = Rgba(0xE5, 0x20, 0x20, 0xFF);
    p.stroke(&[v(x, y), v(x, y + h)], w * 0.20, red);
    p.stroke(&[v(x + w, y), v(x + w, y + h)], w * 0.20, red);
    p.stroke(&[v(x + w * 0.08, y + h * 0.02), v(x + w * 0.92, y + h * 0.98)], w * 0.18, red);
}

/// The note shown in place of lyrics once a lookup found none.
fn lyric_note(on: bool, lines: Option<&Vec<LyricLine>>) -> Option<&'static str> {
    (on && lines.is_some_and(|l| l.is_empty())).then_some(NO_LYRICS)
}
const ON_ACCENT: Rgba = Rgba(0x10, 0x10, 0x12, 0xFF);

fn v(x: f32, y: f32) -> windows::Foundation::Numerics::Vector2 {
    windows::Foundation::Numerics::Vector2 { x, y }
}

/// A filled polygon with softly rounded corners.
fn soft(p: &mut Painter, pts: &[windows::Foundation::Numerics::Vector2; 3], c: Rgba) {
    p.fill_polygon(pts, c);
    let ring = [pts[0], pts[1], pts[2], pts[0]];
    p.stroke(&ring, 2.5, c);
}

fn play_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, c: Rgba) {
    soft(p, &[v(cx - s * 0.36, cy - s * 0.5), v(cx + s * 0.5, cy), v(cx - s * 0.36, cy + s * 0.5)], c);
}

fn pause_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, c: Rgba) {
    let w = s * 0.3;
    for x in [cx - s * 0.12 - w, cx + s * 0.12] {
        p.round_rect(RectF { x, y: cy - s * 0.5, w, h: s }, 2.5, c);
    }
}

/// Two triangles pointing right (`dir` = 1) or left (`dir` = -1).
fn skip_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, dir: f32, c: Rgba) {
    let w = s * 0.5;
    let h = s * 0.62;
    for i in [0.0, 1.0] {
        let x0 = cx + dir * (i * w - w);
        soft(p, &[v(x0, cy - h / 2.0), v(x0 + dir * w, cy), v(x0, cy + h / 2.0)], c);
    }
}

/// Redraw for the original music wave or a short press feedback fade.
fn frame_interval(moving: bool, press_age_ms: Option<u64>) -> Option<u32> {
    let fading = press_age_ms.is_some_and(|a| a <= PRESS_MS);
    (moving || fading).then_some(FRAME_MS)
}

/// The pressed button's glow strength, 1 at the press down to nothing.
fn press_glow(age_ms: u64) -> Option<f32> {
    (age_ms < PRESS_MS).then(|| 1.0 - age_ms as f32 / PRESS_MS as f32)
}

/// Optimistic local change after a button press, so the panel reacts
/// before the app reports back; the next snapshot replaces it.
fn local_update(s: &mut MediaSnapshot, a: MusicAction, now: u64) {
    match a {
        MusicAction::PlayPause => {
            s.position_ms = estimate_position(s, now);
            s.updated_at_ms = now;
            s.playing = !s.playing;
        }
        MusicAction::Seek(f) => {
            s.position_ms = (f.clamp(0.0, 1.0) as f64 * s.duration_ms as f64) as u64;
            s.updated_at_ms = now;
        }
        MusicAction::Next | MusicAction::Prev => {
            s.position_ms = 0;
            s.updated_at_ms = now;
        }
    }
}

/// Geometry for the new split player. The cover is confined below the tabs;
/// metadata, media times and action regions are in a separate right column.
#[derive(Clone, Copy, Debug)]
struct MusicLayout {
    cover: Option<RectF>,
    title: RectF,
    wave: RectF,
    times: RectF,
    transport: RectF,
    volume: Option<RectF>,
    lyrics: Option<RectF>,
}

fn music_layout(area: RectF, with_volume: bool, with_lyrics: bool) -> MusicLayout {
    let (w, h) = (area.w.max(0.0), area.h.max(0.0));
    // The compact card uses a square cover beside the title and full-width
    // controls below. Keep all drag regions within the same card.
    if h >= 190.0 && w >= 240.0 && (w < 470.0 || h >= 220.0) {
        let volume_h = if with_volume { 24.0 } else { 0.0 };
        let lyrics_h = if with_lyrics { 34.0 } else { 0.0 };
        let header_h = (h - 94.0 - volume_h - lyrics_h).clamp(38.0, 76.0);
        let gap = ((h - header_h - 86.0 - volume_h - lyrics_h) / 3.0).max(1.0);
        let cover = RectF { w: header_h, h: header_h, ..area };
        let title = RectF { x: area.x + header_h + 12.0, w: w - header_h - 12.0, h: header_h.min(57.0),
            y: area.y + (header_h - 57.0).max(0.0) / 2.0 };
        let wave = RectF { y: area.y + header_h + gap, h: 26.0, ..area };
        let times = RectF { y: wave.y + wave.h, h: 16.0, ..area };
        let transport = RectF { y: times.y + times.h + gap, h: 44.0, ..area };
        let volume = with_volume.then_some(RectF { y: transport.y + transport.h, h: 22.0, ..area });
        let lyrics = with_lyrics.then_some(RectF { y: area.y + h - 32.0, h: 32.0, ..area });
        return MusicLayout { cover: Some(cover), title, wave, times, transport, volume, lyrics };
    }
    let cover_w = (h * COVER_ASPECT).min(w * 0.44).min(w - 260.0 - 12.0).min(360.0).max(0.0);
    let cover = if cover_w >= 72.0 {
        let cover_h = cover_w / COVER_ASPECT;
        Some(RectF { x: area.x, y: area.y + (h - cover_h) / 2.0, w: cover_w, h: cover_h })
    } else { None };
    let x = cover.map_or(area.x, |r| r.x + r.w + 12.0);
    let width = (area.x + w - x).max(0.0);
    let lyrics = with_lyrics && h >= 176.0;
    let volume = with_volume && h >= 108.0;
    // In the normal 190 DIP content area the 26 DIP waveform is unchanged.
    // Only on very short fitted screens do all rows shrink proportionally.
    let heights = [
        if lyrics { 40.0 } else { 58.0 },
        26.0, 16.0, 44.0,
        if volume { 22.0 } else { 0.0 },
        if lyrics { 32.0 } else { 0.0 },
    ];
    let used = heights.iter().filter(|v| **v > 0.0).count();
    let desired = heights.iter().sum::<f32>() + (used.saturating_sub(1) as f32) * 2.0;
    let scale = (h / desired).min(1.0);
    let mut y = area.y + (h - desired * scale).max(0.0) / 2.0;
    let mut rows = [RectF::default(); 6];
    for (i, size) in heights.into_iter().enumerate() {
        if size == 0.0 { continue; }
        rows[i] = RectF { x, y, w: width, h: size * scale };
        y += (size + 2.0) * scale;
    }
    MusicLayout { cover, title: rows[0], wave: rows[1], times: rows[2], transport: rows[3],
        volume: volume.then_some(rows[4]), lyrics: lyrics.then_some(rows[5]) }
}

/// Smoothstep alpha; an opaque middle, narrow, symmetric side fades.
/// Use true premultiplied alpha, so it blends with any existing theme/tint.
fn edge_alpha(x: f32, y: f32) -> f32 {
    fn smooth(v: f32) -> f32 {
        let t = v.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }
    smooth(x / 0.065) * smooth((1.0 - x) / 0.10)
        * smooth(y / 0.018) * smooth((1.0 - y) / 0.018)
}

/// Make a cropped, faded bitmap once per changed source image, using the
/// higher-resolution WIC decode. This bitmap is static; no per-frame filters,
/// layers, gradients, texture uploads or wallpaper sampling.
fn cover_pixels(w: u32, h: u32, src: &[u8]) -> Vec<u8> {
    let mut out = vec![0; (COVER_W * COVER_H * 4) as usize];
    if w == 0 || h == 0 || src.len() != (w as usize).saturating_mul(h as usize).saturating_mul(4) {
        return out;
    }
    let scale = (COVER_W as f32 / w as f32).max(COVER_H as f32 / h as f32);
    let sw = COVER_W as f32 / scale;
    let sh = COVER_H as f32 / scale;
    let left = (w as f32 - sw) / 2.0;
    let top = (h as f32 - sh) / 2.0;
    // Bilinear sampling preserves smooth edges without blurring the opaque centre.
    for y in 0..COVER_H {
        let sy = (top + (y as f32 + 0.5) / scale - 0.5).clamp(0.0, h.saturating_sub(1) as f32);
        let y0 = sy.floor() as u32;
        let y1 = (y0 + 1).min(h - 1);
        let fy = sy - y0 as f32;
        for x in 0..COVER_W {
            let sx = (left + (x as f32 + 0.5) / scale - 0.5).clamp(0.0, w.saturating_sub(1) as f32);
            let x0 = sx.floor() as u32;
            let x1 = (x0 + 1).min(w - 1);
            let fx = sx - x0 as f32;
            let alpha = edge_alpha(x as f32 / (COVER_W - 1) as f32, y as f32 / (COVER_H - 1) as f32);
            let to = ((y * COVER_W + x) * 4) as usize;
            for c in 0..4 {
                let at = |xx, yy| src[((yy * w + xx) * 4) as usize + c] as f32;
                let a = at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx;
                let b = at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx;
                out[to + c] = ((a * (1.0 - fy) + b * fy) * alpha).round() as u8;
            }
        }
    }
    out
}

/// Dark on a light colour, white on a dark one: what reads on `c`.
fn ink_on(c: Rgba) -> Rgba {
    let lum = 0.299 * f32::from(c.0) + 0.587 * f32::from(c.1) + 0.114 * f32::from(c.2);
    if lum >= 140.0 { ON_ACCENT } else { Rgba(0xFF, 0xFF, 0xFF, 0xFF) }
}

/// A small rounded label; returns how wide it is.
fn chip(p: &mut Painter, x: f32, y: f32, label: &str, fg: Rgba, bg: Rgba, room: f32) -> f32 {
    if room < 12.0 { return 0.0; }
    let st = TextStyle { size: 10.5, weight: 600, color: fg, align: Align::Center, ..TextStyle::default() };
    let w = (p.text_width(label, &st).ceil() + 2.0 * CHIP_PAD).min(room);
    let r = RectF { x, y, w, h: CHIP_H };
    p.round_rect(r, CHIP_H / 2.0, bg);
    p.text(label, r, &st);
    w
}

/// Title, artist (in the accent colour), then the app it plays in and,
/// while paused, a "Paused" label.
fn draw_titles(p: &mut Painter, r: RectF, s: &MediaSnapshot, accent: Rgba, playing: bool) {
    let theme = p.theme.clone();
    if r.h < 14.0 || r.w <= 0.0 { return; }
    let title_h = r.h.min(22.0);
    let title = TextStyle { size: 17.0, weight: 700, color: theme.text, ..TextStyle::default() };
    let name = if s.title.is_empty() { tr("Unknown title") } else { s.title.as_str() };
    p.text(name, RectF { h: title_h, ..r }, &title);
    if r.h < 36.0 { return; }
    let artist = TextStyle { size: 13.0, weight: 600, color: theme.text, ..TextStyle::default() };
    let app = app_name(&s.app_id);
    let (second, app_chip) = if s.artist.is_empty() { (app.as_str(), None) } else { (s.artist.as_str(), Some(app.as_str())) };
    let Rgba(red, green, blue, _) = theme.text;
    let faint = Rgba(red, green, blue, 0x16);
    let chip_row = r.h >= 58.0;
    let mut second_w = r.w;
    if !chip_row && r.h >= 40.0 && r.w >= 190.0 {
        if let Some(label) = app_chip.filter(|a| !a.is_empty()) {
            let room = (r.w * 0.32).min(100.0);
            let x = r.x + r.w - room;
            chip(p, x, r.y + title_h, label, theme.subtext, faint, room);
            second_w -= room + 6.0;
        }
    }
    p.text(second, RectF { y: r.y + title_h, w: second_w.max(0.0), h: (r.h - title_h).min(18.0), ..r }, &artist);
    if chip_row {
        let y = r.y + 40.0;
        let mut x = r.x;
        if let Some(label) = app_chip.filter(|a| !a.is_empty()) {
            x += chip(p, x, y, label, theme.subtext, faint, (r.x + r.w - x).max(0.0)) + 6.0;
        }
        if !playing {
            let Rgba(ar, ag, ab, _) = accent;
            chip(p, x, y, tr("Paused"), accent, Rgba(ar, ag, ab, 0x26), (r.x + r.w - x).max(0.0));
        }
    }
}

/// Soft key surfaces: round corners, gentle theme-based highlight, and
/// consistent 44-DIP hit targets without adding any visual timers.
fn draw_controls(
    p: &mut Painter,
    r: RectF,
    playing: bool,
    accent: Rgba,
    glow: Option<(MusicAction, f32)>,
    hits: &mut Vec<HitRegion>,
) {
    if r.h < 18.0 || r.w < 60.0 { return; }
    let theme = p.theme.clone();
    let c = theme.text;
    let cy = r.y + r.h / 2.0;
    let cx = r.x + r.w / 2.0;
    let step = (r.w / 3.0).min(58.0);
    let radius = BUTTON_R.min(r.h / 2.0).min(r.w / 6.0);
    let size = (radius * 0.90).min(19.0);
    for (x, a) in [(cx - step, MusicAction::Prev), (cx, MusicAction::PlayPause), (cx + step, MusicAction::Next)] {
        let rect = RectF { x: x - radius, y: cy - radius, w: radius * 2.0, h: radius * 2.0 };
        let face = rect.inset(2.0);
        let corner = face.h / 2.0;
        let main = a == MusicAction::PlayPause;
        let k = glow.filter(|(pressed, _)| *pressed == a).map_or(0.0, |(_, k)| k);
        let eased = k * k * (3.0 - 2.0 * k);
        let bg = if main { Rgba(accent.0, accent.1, accent.2, (180.0 + eased * 75.0) as u8) }
            else { Rgba(c.0, c.1, c.2, (eased * 40.0) as u8) };
        p.round_rect(face, corner, bg);
        if main { p.sheen(face, corner, Rgba(255, 255, 255, 255), 60); }
        if main {
            // Translucent accent remains readable even on a very dark theme.
            let ink = ink_on(accent);
            if playing { pause_glyph(p, x, cy, size, ink); }
            else { play_glyph(p, x + 1.5, cy, size, ink); }
        } else {
            skip_glyph(p, x, cy, size, if a == MusicAction::Prev { -1.0 } else { 1.0 }, c);
        }
        p.light_as(rect, radius);
        hits.push(HitRegion { rect, action: Action::Music(a), drag: false });
    }
}

/// Original V3.93 progress waveform. Its renderer, rhythm samples, palette,
/// bar count limits and drag mapping are unchanged; only its box moves.
fn draw_seek(p: &mut Painter, r: RectF, frac: f32, playing: bool) {
    p.music_progress(r, frac, playing);
}

/// Lyrics kept for this many recent tracks.
const LYRICS_CACHE: usize = 8;

type TrackKey = (String, String);

/// What is left, counted in whole seconds: it changes together with the time
/// that has passed, not a moment later.
fn left_ms(duration: u64, shown: u64) -> u64 {
    (duration / 1000).saturating_sub(shown / 1000) * 1000
}

pub fn fmt_time(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A short name for the app behind a media session (its AppUserModelID).
pub fn app_name(app_id: &str) -> String {
    let lower = app_id.to_ascii_lowercase();
    let known = [
        ("spotify", "Spotify"),
        ("chrome", "Chrome"),
        ("msedge", "Edge"),
        ("opera", "Opera"),
        ("brave", "Brave"),
        ("vivaldi", "Vivaldi"),
        ("308046b0af4a39cb", "Firefox"),
        ("firefox", "Firefox"),
        ("zunemusic", "Media Player"),
        ("applemusic", "Apple Music"),
        ("youtube", "YouTube"),
    ];
    if let Some((_, name)) = known.iter().find(|(k, _)| lower.contains(k)) {
        return (*name).to_string();
    }
    let last = app_id.rsplit(['!', '\\', '/']).next().unwrap_or(app_id);
    let stem = last.strip_suffix(".exe").or_else(|| last.strip_suffix(".EXE")).unwrap_or(last);
    let mut c = stem.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c.flat_map(|ch| ch.to_lowercase())).collect(),
        None => String::new(),
    }
}

/// The audio row of the player behind a media session, matched by program
/// name: the session's AppUserModelID names it ("Spotify.exe", "Chrome",
/// "SpotifyAB.SpotifyMusic_...!Spotify"), while a row's key is its exe path.
/// None when nothing matches, and the caller keeps the master volume.
fn player_row<'a>(apps: &'a [AppVolume], app_id: &str) -> Option<&'a AppVolume> {
    let id = app_id.to_ascii_lowercase();
    // Firefox publishes a hash of its install path instead of its name.
    let id = if id == "308046b0af4a39cb" { "firefox".to_string() } else { id };
    let tokens: Vec<&str> = id.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()).collect();
    apps.iter().find(|a| {
        let exe = a.key.rsplit(['\\', '/']).next().unwrap_or(&a.key).to_ascii_lowercase();
        let stem = exe.strip_suffix(".exe").unwrap_or(&exe);
        !stem.is_empty() && tokens.iter().any(|t| *t == stem || (stem.len() >= 4 && t.starts_with(stem)))
    })
}

fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

pub struct MusicPanel {
    svc: MusicService,
    snap: Option<MediaSnapshot>,
    art_src: Option<Arc<Vec<u8>>>,
    art: Option<ID2D1Bitmap1>,
    expanded: bool,
    faded_cover: Option<ID2D1Bitmap1>,
    art_accent: Option<Rgba>,
    /// Seek fraction while the user drags the bar.
    drag: Option<f32>,
    lyrics_on: bool,
    /// Recent tracks' lyrics (empty = looked up, none found).
    lyrics: VecDeque<(TrackKey, Vec<LyricLine>)>,
    lyrics_pending: Option<TrackKey>,
    /// The last button pressed and when, for its fading glow.
    pressed: Option<(MusicAction, u64)>,
    /// The position last shown, for the track it belongs to.
    shown_pos: Option<(TrackKey, u64)>,
    /// The volume row's level and mute: the player's own when its audio
    /// session is found (`volume_key` is then its exe path), else the
    /// speakers' master volume.
    audio: Option<Audio>,
    volume: Option<(f32, bool)>,
    volume_key: Option<String>,
    /// For while nothing plays.
    last: Option<empty::Last>,
    places: Vec<empty::Place>,
    brands: Brands,
}

impl MusicPanel {
    pub fn new(tx: EventSender) -> Self {
        MusicPanel {
            svc: MusicService::start(tx),
            snap: None,
            art_src: None,
            art: None,
            expanded: false,
            faded_cover: None,
            art_accent: None,
            drag: None,
            lyrics_on: false,
            lyrics: VecDeque::new(),
            lyrics_pending: None,
            pressed: None,
            shown_pos: None,
            audio: None,
            volume: None,
            volume_key: None,
            last: None,
            places: Vec::new(),
            brands: Brands::default(),
        }
    }

    /// Re-reads the default speaker (it may have changed) and the volume
    /// row: the followed player's own level when its session is found, so
    /// the slider moves that player and not everything; else the master.
    fn refresh_volume(&mut self) {
        self.audio = Audio::new().ok();
        self.volume_key = None;
        self.volume = self.audio.as_ref().and_then(Audio::volume);
        let row = match (&self.audio, &self.snap) {
            (Some(audio), Some(snap)) => player_row(&audio.apps(), &snap.app_id).map(|r| (r.level, r.muted, r.key.clone())),
            _ => None,
        };
        if let Some((level, muted, key)) = row {
            self.volume = Some((level, muted));
            self.volume_key = Some(key);
        }
    }

    /// The volume row under the play buttons: a mute button and a bar.
    fn draw_volume(&self, p: &mut Painter, r: RectF, accent: Rgba, hits: &mut Vec<HitRegion>) {
        let Some((level, muted)) = self.volume else { return };
        let theme = p.theme.clone();
        if r.w < 64.0 || r.h < 20.0 { return; }
        let y = r.y + r.h / 2.0;
        let icon = RectF { x: r.x + 4.0, y: y - 10.0, w: 20.0, h: 20.0 };
        p.icon(crate::controls::panel::volume_glyph(level, muted), icon, 12.0, theme.subtext);
        hits.push(HitRegion { rect: icon, action: Action::ToggleMute, drag: false });
        let x = icon.x + icon.w + 8.0;
        let bar = RectF { x, y: y - 6.0, w: (r.x + r.w - 10.0 - x).max(0.0), h: 12.0 };
        p.slider(bar, level, if muted { theme.subtext } else { accent });
        // A taller grab area than the bar; x and width must match the bar.
        hits.push(HitRegion { rect: RectF { y: r.y, h: r.h, ..bar }, action: Action::VolumeBar, drag: true });
    }

    fn lines_for(&self, key: &TrackKey) -> Option<&Vec<LyricLine>> {
        self.lyrics.iter().find(|(k, _)| k == key).map(|(_, l)| l)
    }

    /// Asks LRCLIB once per track, only when lyrics are turned on.
    fn maybe_fetch_lyrics(&mut self, ctx: &Ctx) {
        self.lyrics_on = ctx.cfg.music.lyrics;
        let Some(s) = &self.snap else { return };
        if !self.lyrics_on || s.title.is_empty() {
            return;
        }
        let key = (s.title.clone(), s.artist.clone());
        if self.lines_for(&key).is_some() || self.lyrics_pending.as_ref() == Some(&key) {
            return;
        }
        self.lyrics_pending = Some(key.clone());
        fetch(ctx.tx.clone(), TrackQuery { key, album: s.album.clone(), duration_ms: s.duration_ms });
    }

    /// The current and next lyric lines, when lyrics are on and known.
    fn lyric_pair(&self, s: &MediaSnapshot, pos_ms: u64) -> Option<(String, String)> {
        if !self.lyrics_on {
            return None;
        }
        let lines = self.lines_for(&(s.title.clone(), s.artist.clone()))?;
        let i = current_line(lines, pos_ms)?;
        let next = lines.get(i + 1).map(|l| l.text.clone()).unwrap_or_default();
        Some((lines[i].text.clone(), next))
    }

    fn accent(&self, theme_accent: Rgba) -> Rgba {
        theme_accent
    }

    fn update_art(&mut self, ctx: &Ctx) {
        let src = self.snap.as_ref().and_then(|s| s.art.clone());
        let same = match (&src, &self.art_src) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a.as_slice() == b.as_slice(),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.art = None;
            self.art_accent = None;
            self.faded_cover = None;
            if let Some(bytes) = &src {
                match crate::render::image::decode_art(ctx.dev, bytes, 160) {
                    Ok(thumbnail) => {
                        self.art = Some(thumbnail.bitmap);
                        self.art_accent = thumbnail.accent;
                    }
                    Err(e) => log::debug(&format!("album thumbnail failed: {e}")),
                }
            }
            self.art_src = src;
        }
        // Chromium/Netflix sometimes exposes a video session without a GSMTC
        // thumbnail. Keep the player visual useful by resolving the app icon
        // instead of leaving an empty cover. This is asynchronous and does
        // not block media-session refresh.
        if self.art.is_none()
            && !self.snap.as_ref().is_some_and(is_netflix)
            && let Some(app) = self.snap.as_ref().map(|s| s.app_id.as_str()).filter(|id| !id.is_empty()) {
            crate::ui::app_icons::start(ctx.tx.clone());
            self.art = crate::ui::app_icons::get(app);
        }
        // The thumbnail and accent stay stable when switching tabs. Only
        // the expanded player holds a full-size texture.
        let card = ctx.cfg.panels.iter().any(|name| PanelId::from_config_name(name) == Some(PanelId::Calendar));
        if self.expanded && !card && self.faded_cover.is_none() && let Some(bytes) = &self.art_src {
            let cover = decode_pixels(bytes, ART_DECODE_PX).and_then(|(w, h, px)| {
                upload_pbgra(ctx.dev, COVER_W, COVER_H, &cover_pixels(w, h, &px))
            });
            match cover {
                Ok(bitmap) => self.faded_cover = Some(bitmap),
                Err(e) => log::debug(&format!("album cover failed: {e}")),
            }
        }
    }

    /// Optimistic local update so buttons feel instant; the next snapshot
    /// from the session replaces it.
    fn apply_local(&mut self, a: MusicAction) {
        let now = now_ms();
        if !matches!(a, MusicAction::Seek(_)) {
            self.pressed = Some((a, now));
        }
        if let Some(s) = &mut self.snap {
            local_update(s, a, now);
        }
        // A seek or track change is a real jump: don't hold the old time.
        self.shown_pos = None;
    }

    /// Static edge-to-edge cover. Never paint the header, tabs, time or
    /// interactive column; the cached pixels already have soft edges.
    fn draw_art(&self, p: &mut Painter, art: RectF) {
        let theme = p.theme.clone();
        p.push_clip(art);
        if self.snap.as_ref().is_some_and(is_netflix) && self.art_src.is_none() {
            draw_netflix_mark(p, art);
        } else if art.w == art.h && let Some(bmp) = &self.art {
            p.image(bmp, art, art.h * 0.21);
        } else if let Some(bmp) = &self.faded_cover {
            p.scaled_image(bmp, art);
        } else if let Some(bmp) = &self.art {
            // The unfaded thumbnail remains usable if the second upload failed.
            p.image(bmp, art.inset(4.0), 12.0);
        } else {
            p.round_rect(art.inset(12.0), 16.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x14));
            p.icon(GLYPH_MUSIC, art, 38.0, theme.subtext);
        }
        p.pop_clip();
    }
}

impl Panel for MusicPanel {
    fn id(&self) -> PanelId {
        PanelId::Music
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.expanded = true;
        self.update_art(ctx);
        if self.snap.is_none() {
            self.places = empty::places(ctx.dev, &ctx.cfg.music.player, ctx.cfg.taskbar.pinned.as_deref().unwrap_or_default(), ctx.cfg.music.icons_only);
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.expanded = false;
        self.faded_cover = None;
        self.places = Vec::new();
        self.brands = Brands::default();
        self.drag = None;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let Some(s) = self.snap.clone() else { return empty::draw(p, area, self.last.as_ref(), &self.places, &mut self.brands, hits) };
        let accent = self.accent(theme.accent);
        let now = now_ms();
        let key = (s.title.clone(), s.artist.clone());
        let last = self.shown_pos.as_ref().filter(|(k, _)| *k == key).map(|(_, p)| *p);
        let pos = steady_position(last, estimate_position(&s, now), s.playing);
        let lyric = self.lyric_pair(&s, pos);
        let note = lyric_note(self.lyrics_on, self.lines_for(&key));
        self.shown_pos = Some((key, pos));
        let layout = music_layout(area, self.volume.is_some(), lyric.is_some() || note.is_some());
        if let Some(cover) = layout.cover {
            self.draw_art(p, cover);
        }
        draw_titles(p, layout.title, &s, accent, s.playing);
        let glow = self.pressed.and_then(|(a, at)| press_glow(now.saturating_sub(at)).map(|k| (a, k)));
        draw_controls(p, layout.transport, s.playing, accent, glow, hits);
        if let Some(volume) = layout.volume {
            self.draw_volume(p, volume, accent, hits);
        }

        let duration = s.duration_ms;
        let frac = match (self.drag, duration) {
            (Some(f), _) => f,
            (None, 0) => 0.0,
            (None, d) => pos as f32 / d as f32,
        };
        draw_seek(p, layout.wave, frac, s.playing);
        if duration > 0 && layout.wave.h > 0.0 && layout.wave.w > 0.0 {
            hits.push(HitRegion { rect: layout.wave, action: Action::Music(MusicAction::Seek(0.0)), drag: true });
        }
        let shown_ms = (frac.clamp(0.0, 1.0) as f64 * duration as f64) as u64;
        let times = layout.times;
        let mono = TextStyle { size: 12.5, weight: 600, color: theme.subtext, mono: true, ..TextStyle::default() };
        let half = (times.w - 6.0).max(0.0) / 2.0;
        if times.h >= 12.0 && half > 0.0 {
            p.text(&fmt_time(shown_ms), RectF { w: half, ..times }, &mono);
            let rem = format!("-{}", fmt_time(left_ms(duration, shown_ms)));
            p.text(&rem, RectF { x: times.x + times.w - half, w: half, ..times }, &TextStyle { align: Align::Right, ..mono });
        }

        if let Some(lyrics) = layout.lyrics {
            if let Some((cur, next)) = lyric {
                let st = TextStyle { size: 13.0, weight: 700, color: theme.text, align: Align::Center, ..TextStyle::default() };
                let line = lyrics.h / 2.0;
                p.text(&cur, RectF { h: line, ..lyrics }, &st);
                let nx = TextStyle { size: 11.5, weight: 400, color: theme.subtext, ..st };
                p.text(&next, RectF { y: lyrics.y + line, h: line, ..lyrics }, &nx);
            } else if let Some(n) = note {
                let st = TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
                p.text(tr(n), lyrics, &st);
            }
        }
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        match a {
            Action::Listen(i) => {
                if let Some(place) = self.places.get(*i) {
                    crate::controls::system::open(&place.target);
                    ctx.tx.send(AppEvent::CloseIsland);
                }
                false
            }
            Action::Music(m) => {
                self.drag = None;
                self.svc.act(*m);
                self.apply_local(*m);
                true
            }
            Action::SeekPreview(f) => {
                self.drag = Some(f.clamp(0.0, 1.0));
                true
            }
            Action::SetVolume(f) => {
                let f = f.clamp(0.0, 1.0);
                if let Some(a) = &self.audio {
                    let done = match &self.volume_key {
                        Some(key) => a.set_app_volume(key, f),
                        None => a.set_volume(f),
                    };
                    if let Err(e) = done {
                        log::debug(&format!("music volume: {e}"));
                    }
                }
                if let Some(v) = &mut self.volume {
                    v.0 = f;
                    if f > 0.0 {
                        v.1 = false;
                    }
                }
                true
            }
            Action::ToggleMute => {
                if let (Some(a), Some(v)) = (&self.audio, &mut self.volume) {
                    let m = !v.1;
                    let done = match &self.volume_key {
                        Some(key) => a.set_app_mute(key, m),
                        None => a.set_speaker_mute(m),
                    };
                    match done {
                        Ok(()) => v.1 = m,
                        Err(e) => log::debug(&format!("music mute: {e}")),
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::Media(snap) => {
                let before = std::mem::replace(&mut self.snap, snap.clone());
                if let (Some(s), None) = (before, snap) {
                    self.last = Some(empty::Last { title: s.title, artist: s.artist, art: self.art.clone() });
                    self.places = empty::places(ctx.dev, &ctx.cfg.music.player, ctx.cfg.taskbar.pinned.as_deref().unwrap_or_default(), ctx.cfg.music.icons_only);
                }
                self.update_art(ctx);
                self.maybe_fetch_lyrics(ctx);
                self.refresh_volume();
                true
            }
            AppEvent::Volume { level, muted } => {
                // The master volume moved; the row shows the player's own
                // level when it has one, and that did not change.
                if self.volume_key.is_some() {
                    false
                } else {
                    self.volume = Some((*level, *muted));
                    self.snap.is_some()
                }
            }
            AppEvent::Lyrics { key, lines } => {
                if self.lyrics_pending.as_ref() == Some(key) {
                    self.lyrics_pending = None;
                }
                if self.lyrics.len() >= LYRICS_CACHE {
                    self.lyrics.pop_front();
                }
                self.lyrics.push_back((key.clone(), lines.clone()));
                true
            }
            AppEvent::AppIcon { .. } => {
                // The asynchronous app-icon worker may finish after the
                // media snapshot. Rebind the fallback cover when it arrives.
                self.update_art(ctx);
                true
            }
            _ => false,
        }
    }

    fn tick_ms(&self) -> Option<u32> {
        let moving = self.snap.as_ref().is_some_and(|s| s.playing);
        let age = self.pressed.map(|(_, at)| now_ms().saturating_sub(at));
        frame_interval(moving, age)
    }

    fn has_media(&self) -> bool { self.snap.is_some() }

    fn activity_progress(&self) -> Option<f32> {
        let s = self.snap.as_ref()?;
        (s.playing && s.duration_ms > 0).then(|| (estimate_position(s, now_ms()) as f64 / s.duration_ms as f64).clamp(0.0, 1.0) as f32)
    }

    fn live_color(&self) -> Option<Rgba> {
        self.snap.as_ref().filter(|s| s.playing).map(|_| self.art_accent.unwrap_or(Rgba(0xFF, 0xFF, 0xFF, 0xFF)))
    }

    fn live(&self) -> Option<Live> {
        let s = self.snap.as_ref()?;
        if !s.playing {
            return None;
        }
        Some(Live {
            art: self.art.clone(),
            color: self.art_accent.unwrap_or(Rgba(0xFF, 0xFF, 0xFF, 0xFF)),
            playing: true,
            title: s.title.clone(),
            artist: s.artist.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::painter::shot;

    #[test]
    fn no_lyrics_note_shows_only_after_a_lookup_found_none() {
        let line = LyricLine { at_ms: 0, text: "la".into() };
        assert_eq!(lyric_note(true, Some(&Vec::new())), Some(NO_LYRICS));
        assert_eq!(lyric_note(true, Some(&vec![line])), None);
        assert_eq!(lyric_note(true, None), None);
        assert_eq!(lyric_note(false, Some(&Vec::new())), None);
    }

    #[test]
    fn redraws_fast_only_while_playing_or_a_press_fades() {
        assert_eq!(frame_interval(true, None), Some(FRAME_MS));
        assert_eq!(frame_interval(false, None), None);
        assert_eq!(frame_interval(false, Some(50)), Some(FRAME_MS));
        assert_eq!(frame_interval(false, Some(PRESS_MS + 1)), None);
    }

    #[test]
    fn press_glow_fades_out() {
        assert_eq!(press_glow(0), Some(1.0));
        let mid = press_glow(PRESS_MS / 2).unwrap();
        assert!(mid > 0.0 && mid < 1.0);
        assert_eq!(press_glow(PRESS_MS), None);
    }

    #[test]
    fn skipping_restarts_the_bar_at_once() {
        for a in [MusicAction::Next, MusicAction::Prev] {
            let mut s = MediaSnapshot {
                playing: true,
                position_ms: 90_000,
                duration_ms: 200_000,
                updated_at_ms: 1_000,
                rate: 1.0,
                ..Default::default()
            };
            local_update(&mut s, a, 5_000);
            assert_eq!(estimate_position(&s, 5_000), 0);
        }
    }

    #[test]
    fn time_formats_as_minutes_and_hours() {
        // Both change at the same moment.
        assert_eq!((left_ms(10_700, 2_999), left_ms(10_700, 3_000), left_ms(0, 5)), (8_000, 7_000, 0));
        assert_eq!(fmt_time(0), "0:00");
        assert_eq!(fmt_time(187_400), "3:07");
        assert_eq!(fmt_time(3_725_000), "1:02:05");
    }

    #[test]
    fn app_names_are_friendly() {
        assert_eq!(app_name("Spotify.exe"), "Spotify");
        assert_eq!(app_name("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), "Spotify");
        assert_eq!(app_name("Chrome"), "Chrome");
        assert_eq!(app_name("Opera.exe"), "Opera");
        assert_eq!(app_name("MSEdge"), "Edge");
        assert_eq!(app_name("308046B0AF4A39CB"), "Firefox");
        assert_eq!(app_name("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), "Media Player");
        assert_eq!(app_name("vlc.exe"), "Vlc");
    }

    #[test]
    fn the_player_row_is_found_by_program_name() {
        let app = |key: &str| AppVolume { key: key.into(), name: String::new(), level: 0.5, muted: false };
        let apps = vec![app(r"c:\apps\Spotify.exe"), app(r"c:\apps\chrome.exe"), app(r"c:\apps\msedge.exe"), app(r"c:\apps\firefox.exe")];
        let key = |id| player_row(&apps, id).map(|r| r.key.as_str());
        assert_eq!(key("Spotify.exe"), Some(r"c:\apps\Spotify.exe"));
        assert_eq!(key("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), Some(r"c:\apps\Spotify.exe"));
        assert_eq!(key("Chrome"), Some(r"c:\apps\chrome.exe"));
        assert_eq!(key("MSEdge"), Some(r"c:\apps\msedge.exe"));
        assert_eq!(key("308046B0AF4A39CB"), Some(r"c:\apps\firefox.exe"));
        assert_eq!(key("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), None);
        assert_eq!(key(""), None);
    }

    fn playing() -> MusicPanel {
        let (tx, _rx) = EventSender::new(Default::default());
        let mut m = MusicPanel::new(tx);
        m.snap = Some(MediaSnapshot {
            app_id: String::new(),
            title: "Evening over the hills".into(),
            artist: "The Paper Lanterns".into(),
            album: "Slow Roads".into(),
            playing: true,
            video: false,
            position_ms: 83_000,
            duration_ms: 214_000,
            updated_at_ms: now_ms(),
            rate: 1.0,
            art: None,
        });
        m.art_accent = Some(Rgba(0xFF, 0xA8, 0x8C, 0xFF));
        m.volume = Some((0.62, false));
        m.lyrics_on = true;
        let line = |at_ms, text: &str| LyricLine { at_ms, text: text.into() };
        m.lyrics.push_back((("Evening over the hills".into(), "The Paper Lanterns".into()), vec![line(80_000, "And the lights come on below"), line(88_000, "One by one by one")]));
        m
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_music() {
        let mut m = playing();
        shot::tab(PanelId::Music, |p, area, hits| {
            m.art = Some(shot::landscape(p, 320, 320, 0));
            m.draw(p, area, hits);
        });
    }

    #[test]
    fn cover_and_player_regions_stay_in_separate_lanes() {
        for w in [120.0, 240.0, 320.0, 424.0, 472.0, 592.0, 900.0] {
            for h in [70.0, 108.0, 150.0, 176.0, 190.0, 250.0, 400.0] {
                for lyrics in [false, true] {
                    for volume in [false, true] {
                        let area = RectF { x: 24.0, y: 78.0, w, h };
                        let l = music_layout(area, volume, lyrics);
                        let boxes = [l.cover, Some(l.title), Some(l.wave), Some(l.times), Some(l.transport), l.volume, l.lyrics];
                        let rects: Vec<_> = boxes.into_iter().flatten().collect();
                        for (i, r) in rects.iter().enumerate() {
                            assert!(r.x >= area.x && r.y >= area.y && r.w >= 0.0 && r.h >= 0.0 && r.x + r.w <= area.x + w + 0.01 && r.y + r.h <= area.y + h + 0.01, "{w} {h} {r:?}");
                            for b in &rects[i + 1..] {
                                assert!(r.intersection(*b).is_none(), "{r:?} {b:?}");
                            }
                        }
                        if w >= 472.0 && h >= 190.0 {
                            assert!(l.cover.is_some() && l.wave.h == 26.0 && l.transport.h == 44.0);
                            assert_eq!(l.lyrics.is_some(), lyrics);
                            assert_eq!(l.volume.is_some(), volume);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_play_button_icon_reads_on_light_and_dark_colours() {
        assert_eq!(ink_on(Rgba(0xFF, 0xA8, 0x8C, 0xFF)), ON_ACCENT);
        assert_eq!(ink_on(Rgba(0x2B, 0xE4, 0xEA, 0xFF)), ON_ACCENT);
        assert_eq!(ink_on(Rgba(0x5A, 0x2D, 0x82, 0xFF)), Rgba(0xFF, 0xFF, 0xFF, 0xFF));
    }

    #[test]
    fn expanded_player_uses_theme_accent_not_album_accent() {
        let m = playing();
        let theme = Rgba(120, 65, 100, 255);
        assert_eq!(m.accent(theme), theme);
    }

    #[test]
    fn cover_fades_premultiplied_channels_at_both_edges() {
        let src = [40u8, 80, 120, 160].repeat(4);
        let out = cover_pixels(2, 2, &src);
        let at = |x: u32, y: u32| &out[((y * COVER_W + x) * 4) as usize..][..4];
        assert_eq!(at(0, COVER_H / 2), &[0, 0, 0, 0]);
        assert_eq!(at(COVER_W - 1, COVER_H / 2), &[0, 0, 0, 0]);
        assert_eq!(at(COVER_W / 2, COVER_H / 2), &[40, 80, 120, 160]);
        assert_eq!(at(COVER_W * 4 / 5, COVER_H / 2), &[40, 80, 120, 160]);
        assert!(out.chunks_exact(4).all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]));
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_music_long_title_paused() {
        let mut m = playing();
        if let Some(s) = m.snap.as_mut() {
            s.title = "Evening over the hills (the long version, live)".into();
            s.playing = false;
            s.app_id = "Spotify.exe".into();
        }
        shot::tab_as("tab-music-paused", PanelId::Music, |p, area, hits| {
            m.art = Some(shot::landscape(p, 320, 320, 0));
            m.draw(p, area, hits);
        });
    }

    /// A short sequence of the original waveform, sampled every 40 ms.
    #[test]
    #[ignore = "for scripts/film.py"]
    fn film_music() {
        // As in the app: the music service needs COM on the thread that drops it.
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let mut m = playing();
        let start = std::time::Instant::now();
        for i in 0..40 {
            let at = std::time::Duration::from_millis(i * 40);
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            shot::tab_as(&format!("film-music-{i:03}"), PanelId::Music, |p, area, hits| {
                m.art = Some(shot::landscape(p, 320, 320, 0));
                m.snap.as_mut().unwrap().updated_at_ms = now_ms();
                m.draw(p, area, hits);
            });
        }
    }
}
