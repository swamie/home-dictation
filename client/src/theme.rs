//! What the overlay looks like: the speaking pill, and the live transcript
//! panel above it.
//!
//! Pure pixel code with no Windows calls, so the exact same drawing can be
//! previewed on any machine (`cargo run --example preview`). Every edge is
//! anti-aliased from a signed distance, and all sizes are multiplied by the
//! screen scale so the overlay is drawn at the monitor's real resolution
//! instead of being stretched (and blurred) by Windows.

#![cfg_attr(not(windows), allow(dead_code))]

use ab_glyph::{point, Font, FontArc, PxScale, ScaleFont};

#[derive(Clone, Copy)]
pub struct Rgb(pub f32, pub f32, pub f32);

const fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    Rgb(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0)
}

const BG: Rgb = rgb(24, 24, 28);
const BG_ALPHA: f32 = 235.0 / 255.0;
const FG: Rgb = rgb(235, 235, 240);
const OLD_TEXT: Rgb = rgb(165, 165, 176);
const DIM: Rgb = rgb(120, 120, 130);
const DRAFT_TEXT: Rgb = rgb(125, 125, 138);
const RED: Rgb = rgb(239, 68, 68);

/// Pill size in unscaled pixels. Same as the original GDI pill.
const PILL_W: f32 = 132.0;
const PILL_H: f32 = 38.0;
const PANEL_W: f32 = 480.0;
const PANEL_PAD: f32 = 14.0;
const GAP: f32 = 10.0;
const FONT_PX: f32 = 15.0;
const LINE_H: f32 = 21.0;
pub const MAX_LINES: usize = 4;
/// Seconds the newest piece takes to fade from grey to white.
const FADE_IN: f32 = 0.5;

/// Premultiplied RGBA, 0 to 1.
pub struct Canvas {
    pub w: usize,
    pub h: usize,
    px: Vec<[f32; 4]>,
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Canvas {
        Canvas { w, h, px: vec![[0.0; 4]; w * h] }
    }

    pub fn clear(&mut self) {
        self.px.fill([0.0; 4]);
    }

    fn blend(&mut self, x: i32, y: i32, c: Rgb, a: f32) {
        if a <= 0.0 || x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h {
            return;
        }
        let a = a.min(1.0);
        let p = &mut self.px[y as usize * self.w + x as usize];
        let k = 1.0 - a;
        *p = [c.0 * a + p[0] * k, c.1 * a + p[1] * k, c.2 * a + p[2] * k, a + p[3] * k];
    }

    /// Premultiplied BGRA, the layout UpdateLayeredWindow wants.
    pub fn write_bgra(&self, out: &mut [u32]) {
        for (o, p) in out.iter_mut().zip(&self.px) {
            let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            *o = q(p[3]) << 24 | q(p[0]) << 16 | q(p[1]) << 8 | q(p[2]);
        }
    }

    /// Straight RGBA bytes, for saving a PNG preview.
    #[allow(dead_code)]
    pub fn to_rgba8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.px.len() * 4);
        for p in &self.px {
            let a = p[3];
            let un = |v: f32| if a > 0.0 { (v / a * 255.0 + 0.5).min(255.0) as u8 } else { 0 };
            out.extend_from_slice(&[un(p[0]), un(p[1]), un(p[2]), (a * 255.0 + 0.5) as u8]);
        }
        out
    }
}

#[derive(Clone, Copy)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

/// Signed distance from a point to a rounded rectangle, negative inside.
fn rrect_sdf(px: f32, py: f32, r: Rect, rad: f32) -> f32 {
    let qx = (px - (r.x + r.w / 2.0)).abs() - (r.w / 2.0 - rad);
    let qy = (py - (r.y + r.h / 2.0)).abs() - (r.h / 2.0 - rad);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rad
}

/// Fills a rounded rectangle with one pixel of anti-aliasing on its edge.
fn fill_rrect(c: &mut Canvas, r: Rect, rad: f32, color: Rgb, alpha: f32) {
    let rad = rad.min(r.w / 2.0).min(r.h / 2.0);
    let (x0, y0) = ((r.x - 1.0).floor() as i32, (r.y - 1.0).floor() as i32);
    let (x1, y1) = ((r.x + r.w + 1.0).ceil() as i32, (r.y + r.h + 1.0).ceil() as i32);
    for y in y0..y1 {
        for x in x0..x1 {
            let d = rrect_sdf(x as f32 + 0.5, y as f32 + 0.5, r, rad);
            c.blend(x, y, color, (0.5 - d).clamp(0.0, 1.0) * alpha);
        }
    }
}

fn fill_circle(c: &mut Canvas, cx: f32, cy: f32, radius: f32, color: Rgb) {
    let r = Rect { x: cx - radius, y: cy - radius, w: radius * 2.0, h: radius * 2.0 };
    fill_rrect(c, r, radius, color, 1.0);
}

pub enum Phase {
    Listening,
    Working,
}

/// Everything the pill needs for one frame.
pub struct Pill {
    pub phase: Phase,
    /// Frames since the state changed, at about 30 per second.
    pub frame: u32,
    /// The five level bars, 0 to 1.
    pub bars: [f32; 5],
}

/// Everything the transcript panel needs for one frame.
pub struct Panel<'a> {
    /// Text of each piece transcribed so far, oldest first.
    pub pieces: &'a [String],
    /// Rough draft of what is being said right now. May still change.
    pub draft: &'a str,
    /// Seconds since the newest piece arrived.
    pub newest_age: f32,
    pub working: bool,
    pub frame: u32,
}

pub struct Fonts {
    pub body: FontArc,
}

/// Window size in pixels for a screen scale (1.0 at 100%, 1.5 at 150%).
pub fn window_size(scale: f32) -> (usize, usize) {
    let w = PANEL_W * scale;
    let h = (PANEL_PAD * 2.0 + LINE_H * MAX_LINES as f32 + GAP + PILL_H) * scale;
    (w.ceil() as usize, h.ceil() as usize)
}

/// Draws one frame. The pill sits at the bottom centre, the panel above it.
pub fn draw(c: &mut Canvas, scale: f32, fonts: Option<&Fonts>, pill: Option<&Pill>, panel: Option<&Panel>) {
    c.clear();
    let s = scale;
    let pill_rect = Rect {
        x: (c.w as f32 - PILL_W * s) / 2.0,
        y: c.h as f32 - PILL_H * s,
        w: PILL_W * s,
        h: PILL_H * s,
    };
    if let Some(p) = pill {
        draw_pill(c, s, pill_rect, p);
    }
    if let (Some(p), Some(f)) = (panel, fonts) {
        draw_panel(c, s, &f.body, pill_rect.y - GAP * s, p);
    }
}

fn draw_pill(c: &mut Canvas, s: f32, r: Rect, p: &Pill) {
    fill_rrect(c, r, r.h / 2.0, BG, BG_ALPHA);
    let cy = r.y + r.h / 2.0;
    match p.phase {
        Phase::Listening => {
            // Pulsing red dot, then the level bars.
            let pulse = 1.0 + ((p.frame / 15) % 2) as f32;
            fill_circle(c, r.x + 20.5 * s, cy, (4.5 + pulse) * s, RED);
            for (i, v) in p.bars.iter().enumerate() {
                let h = (4.0 + v * (PILL_H - 14.0)) * s;
                let bar = Rect { x: r.x + (44.0 + i as f32 * 14.0) * s, y: cy - h / 2.0, w: 6.0 * s, h };
                fill_rrect(c, bar, 2.0 * s, FG, 1.0);
            }
        }
        Phase::Working => {
            // Three dots taking turns: transcribing.
            let active = (p.frame / 8) % 3;
            for i in 0..3u32 {
                let x = r.x + r.w / 2.0 + (i as f32 - 1.0) * 18.0 * s - 4.0 * s;
                let (radius, color) = if i == active { (5.0, FG) } else { (3.0, DIM) };
                fill_circle(c, x + 4.0 * s, cy, radius * s, color);
            }
        }
    }
}

fn draw_panel(c: &mut Canvas, s: f32, font: &FontArc, bottom: f32, p: &Panel) {
    let size = FONT_PX * s;
    let max_w = (PANEL_W - PANEL_PAD * 2.0) * s;

    // Each word tagged with how it is drawn.
    let newest = p.pieces.len().saturating_sub(1);
    let words: Vec<(&str, Ink)> = p
        .pieces
        .iter()
        .enumerate()
        .flat_map(|(i, piece)| {
            let ink = if i == newest { Ink::New } else { Ink::Old };
            piece.split_whitespace().map(move |w| (w, ink))
        })
        .chain(p.draft.split_whitespace().map(|w| (w, Ink::Draft)))
        .collect();

    let mut lines = wrap(font, size, &words, max_w);
    let hidden = lines.len().saturating_sub(MAX_LINES);
    lines.drain(..hidden);

    let placeholder = if p.working { "Transcribing" } else { "Listening" };
    let n_lines = lines.len().max(1) as f32;
    let h = (PANEL_PAD * 2.0 + LINE_H * n_lines) * s;
    let panel = Rect { x: (c.w as f32 - PANEL_W * s) / 2.0, y: bottom - h, w: PANEL_W * s, h };
    fill_rrect(c, panel, 14.0 * s, BG, BG_ALPHA);

    let x0 = panel.x + PANEL_PAD * s;
    let ascent = font.as_scaled(PxScale::from(size)).ascent();
    let line_y = |i: usize| panel.y + PANEL_PAD * s + i as f32 * LINE_H * s + (LINE_H * s - size) / 2.0 + ascent;

    if lines.is_empty() {
        let dots = ".".repeat((p.frame / 10 % 4) as usize);
        draw_text(c, font, size, (x0, line_y(0)), &format!("{placeholder}{dots}"), DIM, 1.0);
        return;
    }

    let fade = (p.newest_age / FADE_IN).clamp(0.0, 1.0);
    let space = font.as_scaled(PxScale::from(size)).h_advance(font.glyph_id(' '));
    for (i, line) in lines.iter().enumerate() {
        // The top line dims when older lines have scrolled off above it.
        let alpha = if i == 0 && hidden > 0 { 0.5 } else { 1.0 };
        let mut x = x0;
        for &(word, ink) in line {
            let color = match ink {
                Ink::Old => OLD_TEXT,
                Ink::New => mix(OLD_TEXT, FG, fade),
                Ink::Draft => DRAFT_TEXT,
            };
            x += draw_text(c, font, size, (x, line_y(i)), word, color, alpha) + space;
        }
    }
}

#[derive(Clone, Copy)]
enum Ink {
    /// Older finished text.
    Old,
    /// The newest finished piece, fading in.
    New,
    /// Still being spoken, may change.
    Draft,
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    Rgb(a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, a.2 + (b.2 - a.2) * t)
}

fn text_width(font: &FontArc, size: f32, text: &str) -> f32 {
    let sf = font.as_scaled(PxScale::from(size));
    let mut w = 0.0;
    let mut prev = None;
    for ch in text.chars() {
        let id = sf.glyph_id(ch);
        if let Some(p) = prev {
            w += sf.kern(p, id);
        }
        w += sf.h_advance(id);
        prev = Some(id);
    }
    w
}

/// Greedy word wrap. A word wider than a whole line gets a line of its own.
fn wrap<'a>(font: &FontArc, size: f32, words: &[(&'a str, Ink)], max_w: f32) -> Vec<Vec<(&'a str, Ink)>> {
    let space = text_width(font, size, " ");
    let mut lines: Vec<Vec<(&str, Ink)>> = Vec::new();
    let mut width = 0.0;
    for &(word, ink) in words {
        let w = text_width(font, size, word);
        match lines.last_mut() {
            Some(line) if width + space + w <= max_w => {
                line.push((word, ink));
                width += space + w;
            }
            _ => {
                lines.push(vec![(word, ink)]);
                width = w;
            }
        }
    }
    lines
}

/// Draws one run of text on a baseline and returns its width.
fn draw_text(c: &mut Canvas, font: &FontArc, size: f32, (x, baseline): (f32, f32), text: &str, color: Rgb, alpha: f32) -> f32 {
    let sf = font.as_scaled(PxScale::from(size));
    let mut pen = x;
    let mut prev = None;
    for ch in text.chars() {
        let id = sf.glyph_id(ch);
        if let Some(p) = prev {
            pen += sf.kern(p, id);
        }
        let glyph = id.with_scale_and_position(size, point(pen, baseline));
        if let Some(outline) = font.outline_glyph(glyph) {
            let b = outline.px_bounds();
            outline.draw(|gx, gy, cov| {
                c.blend(b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32, color, cov * alpha)
            });
        }
        pen += sf.h_advance(id);
        prev = Some(id);
    }
    pen - x
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha_at(c: &Canvas, x: usize, y: usize) -> f32 {
        c.px[y * c.w + x][3]
    }

    #[test]
    fn pill_edges_are_anti_aliased() {
        let (w, h) = window_size(1.0);
        let mut c = Canvas::new(w, h);
        let pill = Pill { phase: Phase::Listening, frame: 0, bars: [0.5; 5] };
        draw(&mut c, 1.0, None, Some(&pill), None);
        // Along the pill's rounded left end there must be partly covered
        // pixels, not just fully on or fully off (the old colour key look).
        let partial = (0..w)
            .flat_map(|x| (0..h).map(move |y| (x, y)))
            .filter(|&(x, y)| {
                let a = alpha_at(&c, x, y);
                a > 0.05 && a < 0.85
            })
            .count();
        assert!(partial > 20, "only {partial} soft edge pixels");
    }

    #[test]
    fn scale_makes_the_window_bigger() {
        let (w1, h1) = window_size(1.0);
        let (w2, h2) = window_size(1.5);
        assert!(w2 as f32 >= w1 as f32 * 1.49 && h2 as f32 >= h1 as f32 * 1.49);
    }
}
