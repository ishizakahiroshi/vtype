//! The floating mic, drawn in software so every OS shows the same pixels (child plan C5-C3):
//! idle is a grey disc at 40 % opacity (opaque under the pointer), recording is orange with a
//! ring and a white stop square instead of the mic (a click then stops it; the tray keeps the mic,
//! `draw_tray_recording`), and "just typed" is green with a check mark.
//!
//! Its window (`draw_floating`) adds the ripple while the user speaks and four small buttons at
//! the corners: the templates top left (a list), the input mode top right ("A" English, "カ"
//! katakana, and for the normal mode "あ" in Japanese or a globe in English, since the normal mode
//! hears the browser's language), send bottom right, clear bottom left. The
//! glyphs are drawn as strokes, so no font is needed. The button under the pointer is lighter and
//! a little bigger, so it reads as the one a click goes to.

use tiny_skia::{Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PixmapPaint, Rect, Stroke, Transform};

use crate::i18n::Lang;
use crate::overlay_logic::{button_shown, MicButton, MicPart, BUTTON_RADIUS, ICON_SIZE, MIC_SIZE};
use crate::platform::IconState;
use crate::protocol::InputMode;

pub const IDLE_OPACITY: f32 = 0.4;
pub const IDLE_RGB: (u8, u8, u8) = (0x4b, 0x55, 0x63);
pub const RECORDING_RGB: (u8, u8, u8) = (0xff, 0x7a, 0x3d);
pub const DONE_RGB: (u8, u8, u8) = (0x2e, 0x7d, 0x4f);
pub const MODE_RGB: (u8, u8, u8) = (0x4f, 0x46, 0xe5);
pub const SEND_RGB: (u8, u8, u8) = (0x63, 0x66, 0xf1);
pub const CLEAR_RGB: (u8, u8, u8) = (0x6b, 0x72, 0x80);
pub const TEMPLATES_RGB: (u8, u8, u8) = (0x0d, 0x94, 0x88);
/// The button under the pointer: its colour mixed with this much white, and its radius grown by
/// this much (still inside the click area, `BUTTON_RADIUS * 1.15`).
const HOT_LIGHTEN: f32 = 0.3;
const HOT_GROW: f32 = 1.12;
/// The stop square's side, as a fraction of the mic.
const STOP_SIDE: f32 = 0.28;

fn paint(rgb: (u8, u8, u8), alpha: u8) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(rgb.0, rgb.1, rgb.2, alpha);
    p.anti_alias = true;
    p
}

/// `size` × `size` pixels, premultiplied RGBA. While recording the disc shows the stop square,
/// since a click on the mic then stops it.
pub fn draw_icon(size: u32, state: IconState, hover: bool) -> Pixmap {
    let glyph = match state {
        IconState::Idle => Glyph::Mic,
        IconState::Recording => Glyph::Stop,
        IconState::Done => Glyph::Check,
    };
    draw_disc(size, state, hover, glyph)
}

/// The tray's (menu bar's) recording icon, `size` × `size`: the recording disc with the mic kept
/// on it. A click there opens the menu rather than stopping, so the icon only says "listening",
/// and a stop square would read as "stopped".
pub fn draw_tray_recording(size: u32) -> Pixmap {
    draw_disc(size, IconState::Recording, true, Glyph::Mic)
}

/// What sits on the disc.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Glyph {
    Mic,
    Stop,
    Check,
}

fn draw_disc(size: u32, state: IconState, hover: bool, glyph: Glyph) -> Pixmap {
    let mut pm = Pixmap::new(size.max(8), size.max(8)).expect("non-zero size");
    let s = pm.width() as f32;
    let c = s / 2.0;
    let rgb = match state {
        IconState::Idle => IDLE_RGB,
        IconState::Recording => RECORDING_RGB,
        IconState::Done => DONE_RGB,
    };

    if state == IconState::Recording {
        if let Some(ring) = PathBuilder::from_circle(c, c, s * 0.47) {
            pm.stroke_path(
                &ring,
                &paint(rgb, 110),
                &Stroke { width: s * 0.05, ..Stroke::default() },
                Transform::identity(),
                None,
            );
        }
    }
    if let Some(disc) = PathBuilder::from_circle(c, c, s * 0.40) {
        pm.fill_path(&disc, &paint(rgb, 255), FillRule::Winding, Transform::identity(), None);
    }

    let white = paint((255, 255, 255), 255);
    let line = Stroke { width: (s * 0.06).max(1.5), line_cap: LineCap::Round, ..Stroke::default() };
    match glyph {
        Glyph::Check => {
            let mut pb = PathBuilder::new();
            pb.move_to(s * 0.33, s * 0.51);
            pb.line_to(s * 0.45, s * 0.63);
            pb.line_to(s * 0.68, s * 0.39);
            if let Some(check) = pb.finish() {
                let bold = Stroke { width: (s * 0.08).max(2.0), ..line.clone() };
                pm.stroke_path(&check, &white, &bold, Transform::identity(), None);
            }
        }
        Glyph::Stop => {
            let side = s * STOP_SIDE;
            if let Some(square) = rounded_rect(c - side / 2.0, c - side / 2.0, side, side, side * 0.2) {
                pm.fill_path(&square, &white, FillRule::Winding, Transform::identity(), None);
            }
        }
        Glyph::Mic => {
            // Capsule body.
            let (w, h) = (s * 0.16, s * 0.27);
            if let Some(body) = rounded_rect(c - w / 2.0, s * 0.25, w, h, w / 2.0) {
                pm.fill_path(&body, &white, FillRule::Winding, Transform::identity(), None);
            }
            // Holder, stem and foot.
            let mut pb = PathBuilder::new();
            pb.move_to(c - s * 0.15, s * 0.44);
            pb.quad_to(c - s * 0.15, s * 0.62, c, s * 0.62);
            pb.quad_to(c + s * 0.15, s * 0.62, c + s * 0.15, s * 0.44);
            pb.move_to(c, s * 0.62);
            pb.line_to(c, s * 0.72);
            pb.move_to(c - s * 0.09, s * 0.72);
            pb.line_to(c + s * 0.09, s * 0.72);
            if let Some(holder) = pb.finish() {
                pm.stroke_path(&holder, &white, &line, Transform::identity(), None);
            }
        }
    }

    if state == IconState::Idle && !hover {
        fade(&mut pm, IDLE_OPACITY);
    }
    pm
}

/// The floating mic's whole window, `size` × `size` pixels: the mic (`draw_icon`, at
/// `MIC_SIZE / ICON_SIZE` of the window) in the middle, the ripple's `rings` (spread 0..1,
/// opacity 0..1, from `Ripple::rings`) spreading from its edge to the window's, and the corner
/// buttons that `button_shown` allows. `pointer` is what the pointer is on (`None`: off the mic).
pub fn draw_floating(
    size: u32,
    state: IconState,
    pointer: Option<MicPart>,
    mode: InputMode,
    rings: &[(f32, f32)],
) -> Pixmap {
    draw_floating_in(size, state, pointer, mode, rings, crate::i18n::lang())
}

/// `draw_floating` for the given UI language (the normal mode's badge depends on it).
fn draw_floating_in(
    size: u32,
    state: IconState,
    pointer: Option<MicPart>,
    mode: InputMode,
    rings: &[(f32, f32)],
    lang: Lang,
) -> Pixmap {
    let hover = pointer.is_some();
    let mut pm = Pixmap::new(size.max(8), size.max(8)).expect("non-zero size");
    let s = pm.width() as f32;
    let mic = ((s * MIC_SIZE as f32 / ICON_SIZE as f32).round() as u32).max(8);
    let from = mic as f32 * 0.40;
    let to = s * 0.48;
    for &(t, alpha) in rings {
        let alpha = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
        if let Some(ring) = PathBuilder::from_circle(s / 2.0, s / 2.0, from + (to - from) * t) {
            let stroke = Stroke { width: (s * 0.035).max(1.0), ..Stroke::default() };
            pm.stroke_path(&ring, &paint(RECORDING_RGB, alpha), &stroke, Transform::identity(), None);
        }
    }
    let offset = ((pm.width() - mic) / 2) as i32;
    let icon = draw_icon(mic, state, hover);
    pm.draw_pixmap(offset, offset, icon.as_ref(), &PixmapPaint::default(), Transform::identity(), None);

    let busy_or_hovered = hover || state != IconState::Idle;
    let mut buttons = Pixmap::new(pm.width(), pm.height()).expect("non-zero size");
    for button in MicButton::ALL {
        if button_shown(button, busy_or_hovered, mode == InputMode::Normal) {
            draw_button(&mut buttons, button, mode, lang, pointer == Some(MicPart::Button(button)));
        }
    }
    // Like the mic, the lone mode badge is faint until the pointer comes.
    let opacity = if busy_or_hovered { 1.0 } else { IDLE_OPACITY };
    let layer = PixmapPaint { opacity, ..PixmapPaint::default() };
    pm.draw_pixmap(0, 0, buttons.as_ref(), &layer, Transform::identity(), None);
    pm
}

/// One corner button: a disc with a white rim, and its glyph. `hot`: the pointer is on it.
fn draw_button(pm: &mut Pixmap, button: MicButton, mode: InputMode, lang: Lang, hot: bool) {
    let s = pm.width() as f32;
    let (fx, fy) = button.center();
    let grow = if hot { HOT_GROW } else { 1.0 };
    let (x, y, r) = (s * fx, s * fy, s * BUTTON_RADIUS * grow);
    let rgb = match button {
        MicButton::Templates => TEMPLATES_RGB,
        MicButton::Mode => MODE_RGB,
        MicButton::Send => SEND_RGB,
        MicButton::Clear => CLEAR_RGB,
    };
    let rgb = if hot { lighten(rgb, HOT_LIGHTEN) } else { rgb };
    let white = paint((255, 255, 255), 255);
    if let Some(rim) = PathBuilder::from_circle(x, y, r) {
        pm.fill_path(&rim, &white, FillRule::Winding, Transform::identity(), None);
    }
    if let Some(disc) = PathBuilder::from_circle(x, y, r - (s * 0.025).max(1.0)) {
        pm.fill_path(&disc, &paint(rgb, 255), FillRule::Winding, Transform::identity(), None);
    }
    // The glyph fits a square of half-side g around the centre.
    let g = r * 0.5;
    let stroke = Stroke {
        width: (s * 0.045).max(1.2),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    let mut pb = PathBuilder::new();
    match (button, mode) {
        (MicButton::Mode, InputMode::En) => {
            pb.move_to(x - 0.8 * g, y + g);
            pb.line_to(x, y - g);
            pb.line_to(x + 0.8 * g, y + g);
            pb.move_to(x - 0.45 * g, y + 0.3 * g);
            pb.line_to(x + 0.45 * g, y + 0.3 * g);
        }
        (MicButton::Mode, InputMode::Kana) => {
            // カ: the bar with its hook, then the left-falling stroke.
            pb.move_to(x - 0.85 * g, y - 0.4 * g);
            pb.line_to(x + 0.75 * g, y - 0.4 * g);
            pb.line_to(x + 0.6 * g, y + 0.9 * g);
            pb.line_to(x + 0.25 * g, y + 0.7 * g);
            pb.move_to(x - 0.05 * g, y - g);
            pb.quad_to(x - 0.1 * g, y + 0.4 * g, x - 0.85 * g, y + g);
        }
        (MicButton::Mode, InputMode::Normal) if lang == Lang::En => {
            // A globe, "your language": the outline, a meridian and the equator. Three lines in the
            // badge, so they are thinner than the other glyphs.
            let mut globe = PathBuilder::new();
            globe.push_circle(x, y, g);
            if let Some(meridian) = Rect::from_xywh(x - 0.45 * g, y - g, 0.9 * g, 2.0 * g) {
                globe.push_oval(meridian);
            }
            globe.move_to(x - g, y);
            globe.line_to(x + g, y);
            if let Some(globe) = globe.finish() {
                let thin = Stroke { width: stroke.width * 0.75, ..stroke.clone() };
                pm.stroke_path(&globe, &white, &thin, Transform::identity(), None);
            }
        }
        (MicButton::Mode, InputMode::Normal) => {
            // あ, as the IME shows it next to "A" and "カ": the bar, the downstroke, then the
            // stroke that falls left, loops back up and swells out to the right.
            pb.move_to(x - 0.8 * g, y - 0.55 * g);
            pb.line_to(x + 0.6 * g, y - 0.68 * g);
            pb.move_to(x - 0.22 * g, y - g);
            pb.quad_to(x - 0.3 * g, y + 0.25 * g, x - 0.05 * g, y + 0.8 * g);
            pb.move_to(x + 0.35 * g, y - 0.2 * g);
            pb.quad_to(x + 0.05 * g, y + 0.65 * g, x - 0.55 * g, y + 0.72 * g);
            pb.quad_to(x - 0.95 * g, y + 0.72 * g, x - 0.75 * g, y + 0.3 * g);
            pb.quad_to(x - 0.4 * g, y - 0.1 * g, x + 0.3 * g, y - 0.05 * g);
            pb.quad_to(x + 0.95 * g, y + 0.05 * g, x + 0.85 * g, y + 0.5 * g);
            pb.quad_to(x + 0.75 * g, y + 0.9 * g, x + 0.2 * g, y + g);
        }
        (MicButton::Templates, _) => {
            // A list: three lines, the last one shorter.
            for (dy, w) in [(-0.6, 0.75), (0.0, 0.75), (0.6, 0.35)] {
                pb.move_to(x - 0.75 * g, y + dy * g);
                pb.line_to(x - 0.75 * g + 2.0 * w * g, y + dy * g);
            }
        }
        (MicButton::Send, _) => {
            let mut tri = PathBuilder::new();
            tri.move_to(x - 0.65 * g, y - 0.85 * g);
            tri.line_to(x + 0.9 * g, y);
            tri.line_to(x - 0.65 * g, y + 0.85 * g);
            tri.close();
            if let Some(tri) = tri.finish() {
                pm.fill_path(&tri, &white, FillRule::Winding, Transform::identity(), None);
            }
        }
        (MicButton::Clear, _) => {
            pb.move_to(x - 0.7 * g, y - 0.7 * g);
            pb.line_to(x + 0.7 * g, y + 0.7 * g);
            pb.move_to(x + 0.7 * g, y - 0.7 * g);
            pb.line_to(x - 0.7 * g, y + 0.7 * g);
        }
    }
    if let Some(glyph) = pb.finish() {
        pm.stroke_path(&glyph, &white, &stroke, Transform::identity(), None);
    }
}

fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();
    pb.finish()
}

/// Rounded rectangle filled with `rgba`, for the speech bubble's body.
pub fn draw_rounded_panel(width: u32, height: u32, radius: f32, rgba: (u8, u8, u8, u8)) -> Pixmap {
    let mut pm = Pixmap::new(width.max(1), height.max(1)).expect("non-zero size");
    pm.fill(Color::TRANSPARENT);
    if let Some(path) = rounded_rect(0.5, 0.5, width as f32 - 1.0, height as f32 - 1.0, radius) {
        pm.fill_path(&path, &paint((rgba.0, rgba.1, rgba.2), rgba.3), FillRule::Winding, Transform::identity(), None);
    }
    pm
}

/// The kept words' bubble (plan C11) without its text: the panel, the two buttons and ✕, drawn
/// at `scale` pixels per unit of `layout`. Each system draws the text over it.
pub fn draw_kept(layout: &crate::kept_bubble::Layout, scale: f32) -> Pixmap {
    let width = (layout.width * scale).round() as u32;
    let height = (layout.height * scale).round() as u32;
    let mut pm = draw_rounded_panel(width, height, 10.0 * scale, (255, 255, 255, 250));
    let pill = |pm: &mut Pixmap, a: crate::kept_bubble::Area, rgb: (u8, u8, u8)| {
        let (x, y, w, h) = (a.x * scale, a.y * scale, a.width * scale, a.height * scale);
        if let Some(path) = rounded_rect(x, y, w, h, 6.0 * scale) {
            pm.fill_path(&path, &paint(rgb, 255), FillRule::Winding, Transform::identity(), None);
        }
    };
    pill(&mut pm, layout.copy, (0xe5, 0xe7, 0xeb));
    if layout.insert.width > 0.0 {
        pill(&mut pm, layout.insert, (0x4f, 0x46, 0xe5));
    }
    // ✕: two strokes in the middle of its square.
    let c = layout.close;
    let (cx, cy, r) = ((c.x + c.width / 2.0) * scale, (c.y + c.height / 2.0) * scale, c.width * 0.22 * scale);
    let mut pb = PathBuilder::new();
    pb.move_to(cx - r, cy - r);
    pb.line_to(cx + r, cy + r);
    pb.move_to(cx + r, cy - r);
    pb.line_to(cx - r, cy + r);
    if let Some(cross) = pb.finish() {
        let stroke = Stroke { width: 1.6 * scale, line_cap: LineCap::Round, ..Stroke::default() };
        pm.stroke_path(&cross, &paint(crate::kept_bubble::CAPTION_COLOR, 255), &stroke, Transform::identity(), None);
    }
    pm
}

/// `rgb` mixed with `amount` (0..1) of white.
fn lighten(rgb: (u8, u8, u8), amount: f32) -> (u8, u8, u8) {
    let mix = |c: u8| (f32::from(c) + (255.0 - f32::from(c)) * amount).round() as u8;
    (mix(rgb.0), mix(rgb.1), mix(rgb.2))
}

/// Multiplies every (premultiplied) channel, i.e. the whole image's opacity.
fn fade(pm: &mut Pixmap, opacity: f32) {
    for px in pm.data_mut().iter_mut() {
        *px = (*px as f32 * opacity).round() as u8;
    }
}

/// Premultiplied RGBA → straight RGBA (what tray icons take).
pub fn to_straight_rgba(pm: &Pixmap) -> Vec<u8> {
    let mut out = Vec::with_capacity(pm.data().len());
    for px in pm.pixels() {
        let c = px.demultiply();
        out.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    out
}

/// Premultiplied RGBA → premultiplied BGRA (what Windows' layered windows and cairo's ARGB32
/// take). macOS draws through a PNG instead.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn to_premultiplied_bgra(pm: &Pixmap) -> Vec<u8> {
    let mut out = Vec::with_capacity(pm.data().len());
    for &[r, g, b, a] in pm.data().as_chunks::<4>().0 {
        out.extend_from_slice(&[b, g, r, a]);
    }
    out
}

/// Minimum pixel alpha included in an X11 shape mask when no compositor is running.
/// Low enough to keep the faint idle mic (`IDLE_OPACITY = 0.4`, alpha ≈ 102) while cutting away
/// fully transparent corners (`alpha = 0`) and faint anti-alias fringes.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const SHAPE_MIN_ALPHA: u8 = 32;

/// Horizontal spans `(x, y, width, height)` in logical points covering pixels whose alpha is at
/// least `min_alpha`. Used on X11 when no compositor runs (`shape_combine_region`), so transparent
/// corners of the floating mic and speech bubble are cut out instead of rendering as black.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn opaque_spans(pm: &Pixmap, scale: u32, min_alpha: u8) -> Vec<(i32, i32, i32, i32)> {
    let scale = scale.max(1);
    let pw = pm.width();
    let ph = pm.height();
    let lw = pw.div_ceil(scale);
    let lh = ph.div_ceil(scale);
    let data = pm.data();
    let is_opaque = |lx: u32, ly: u32| -> bool {
        let y0 = ly * scale;
        let y1 = (y0 + scale).min(ph);
        let x0 = lx * scale;
        let x1 = (x0 + scale).min(pw);
        for py in y0..y1 {
            let row = (py * pw) as usize;
            for px in x0..x1 {
                if data[(row + px as usize) * 4 + 3] >= min_alpha {
                    return true;
                }
            }
        }
        false
    };
    let mut out: Vec<(i32, i32, i32, i32)> = Vec::new();
    for ly in 0..lh {
        let mut x = 0u32;
        while x < lw {
            while x < lw && !is_opaque(x, ly) {
                x += 1;
            }
            let start = x;
            while x < lw && is_opaque(x, ly) {
                x += 1;
            }
            if x > start {
                let (rx, ry, rw) = (start as i32, ly as i32, (x - start) as i32);
                if let Some(last) = out.last_mut() {
                    if last.0 == rx && last.2 == rw && last.1 + last.3 == ry {
                        last.3 += 1;
                        continue;
                    }
                }
                out.push((rx, ry, rw, 1));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not a check: draws every look of the floating mic into one PNG to look at by eye, since the
    /// pixel tests cannot say whether a glyph reads well.
    /// `cargo test icon_sheet -- --ignored`, then open `vtype-icon-sheet.png` in the temp folder
    /// (or the path in `VTYPE_ICON_SHEET`).
    #[test]
    #[ignore]
    fn icon_sheet() {
        use crate::ripple::{Ripple, VoiceCue};
        let mut ripple = Ripple::default();
        ripple.set_recording(true);
        ripple.cue(VoiceCue::Speech);
        for _ in 0..12 {
            ripple.tick(0.033);
        }
        let rings = ripple.rings();
        let none = Vec::new();
        let on_mic = Some(MicPart::Mic);
        let looks = [
            (IconState::Idle, None, InputMode::Normal, &none, Lang::Ja),
            (IconState::Idle, on_mic, InputMode::Normal, &none, Lang::Ja),
            (IconState::Idle, on_mic, InputMode::Normal, &none, Lang::En),
            (IconState::Idle, Some(MicPart::Button(MicButton::Send)), InputMode::Normal, &none, Lang::Ja),
            (IconState::Idle, on_mic, InputMode::En, &none, Lang::Ja),
            (IconState::Idle, on_mic, InputMode::Kana, &none, Lang::Ja),
            (IconState::Recording, None, InputMode::Kana, &rings, Lang::Ja),
            (IconState::Done, None, InputMode::Normal, &none, Lang::Ja),
        ];
        let (big, gap, small) = (168u32, 12u32, ICON_SIZE as u32);
        let mut sheet = Pixmap::new((big + gap) * looks.len() as u32 + gap, big + small + gap * 3).unwrap();
        sheet.fill(Color::from_rgba8(30, 30, 30, 255));
        for (i, (state, pointer, mode, rings, lang)) in looks.iter().enumerate() {
            let x = (gap + (big + gap) * i as u32) as i32;
            for (size, y) in [(big, gap), (small, big + gap * 2)] {
                let pm = draw_floating_in(size, *state, *pointer, *mode, rings, *lang);
                sheet.draw_pixmap(x, y as i32, pm.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
            }
        }
        let path = std::env::var_os("VTYPE_ICON_SHEET")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("vtype-icon-sheet.png"));
        sheet.save_png(&path).unwrap();
        println!("wrote {}", path.display());
    }

    fn center(pm: &Pixmap) -> tiny_skia::ColorU8 {
        // Just left of the mic glyph, inside the disc.
        pm.pixel(pm.width() * 3 / 10, pm.height() / 2).unwrap().demultiply()
    }

    /// Inside a corner button, off its glyph (between the centre and the rim, towards the top).
    fn button_pixel(pm: &Pixmap, button: MicButton) -> tiny_skia::ColorU8 {
        let s = pm.width() as f32;
        let (fx, fy) = button.center();
        let (x, y) = (s * fx, s * (fy - BUTTON_RADIUS * 0.75));
        pm.pixel(x as u32, y as u32).unwrap().demultiply()
    }

    const COLOURS: [(MicButton, (u8, u8, u8)); 4] = [
        (MicButton::Templates, TEMPLATES_RGB),
        (MicButton::Mode, MODE_RGB),
        (MicButton::Send, SEND_RGB),
        (MicButton::Clear, CLEAR_RGB),
    ];

    #[test]
    fn the_buttons_show_while_hovered_or_busy() {
        let hovered = draw_floating(56, IconState::Idle, Some(MicPart::Mic), InputMode::Normal, &[]);
        for (button, rgb) in COLOURS {
            let c = button_pixel(&hovered, button);
            assert_eq!((c.red(), c.green(), c.blue()), rgb, "{button:?}");
        }
        let recording = draw_floating(56, IconState::Recording, None, InputMode::Normal, &[]);
        assert_eq!(button_pixel(&recording, MicButton::Send).alpha(), 255);
        // Idle and not hovered: no buttons, and the normal mode has no badge.
        let idle = draw_floating(56, IconState::Idle, None, InputMode::Normal, &[]);
        for button in MicButton::ALL {
            assert_eq!(button_pixel(&idle, button).alpha(), 0, "{button:?}");
        }
    }

    #[test]
    fn only_the_button_under_the_pointer_is_lighter_and_bigger() {
        let s = 56u32;
        for (hot, rgb) in COLOURS {
            let pm = draw_floating(s, IconState::Idle, Some(MicPart::Button(hot)), InputMode::Normal, &[]);
            let c = button_pixel(&pm, hot);
            assert_eq!((c.red(), c.green(), c.blue()), lighten(rgb, HOT_LIGHTEN), "{hot:?}");
            for (other, rgb) in COLOURS.into_iter().filter(|(b, _)| *b != hot) {
                let c = button_pixel(&pm, other);
                assert_eq!((c.red(), c.green(), c.blue()), rgb, "{other:?} while {hot:?} is hot");
            }
        }
        // Just outside the drawn disc of a plain button, inside the grown one (away from the mic).
        let (fx, fy) = MicButton::Clear.center();
        let r = s as f32 * BUTTON_RADIUS * 1.06;
        let at = |pm: &Pixmap| pm.pixel((s as f32 * fx - r) as u32, (s as f32 * fy) as u32).unwrap().alpha();
        let plain = draw_floating(s, IconState::Idle, Some(MicPart::Mic), InputMode::Normal, &[]);
        let hot = draw_floating(s, IconState::Idle, Some(MicPart::Button(MicButton::Clear)), InputMode::Normal, &[]);
        assert!(at(&hot) > at(&plain), "grown: {} vs {}", at(&hot), at(&plain));
    }

    #[test]
    fn the_mode_badge_stays_for_english_and_katakana_and_the_glyphs_differ() {
        let en = draw_floating(56, IconState::Idle, None, InputMode::En, &[]);
        let c = button_pixel(&en, MicButton::Mode);
        // Faded, so the colour comes back only to within rounding.
        let near = |a: u8, b: u8| a.abs_diff(b) <= 4;
        assert!(near(c.red(), MODE_RGB.0) && near(c.green(), MODE_RGB.1) && near(c.blue(), MODE_RGB.2), "{c:?}");
        assert!(c.alpha() > 0 && c.alpha() < 255, "faint while idle: {}", c.alpha());
        assert_eq!(button_pixel(&en, MicButton::Send).alpha(), 0);
        let modes = [InputMode::Normal, InputMode::En, InputMode::Kana];
        for lang in [Lang::Ja, Lang::En] {
            let drawn: Vec<_> = modes
                .iter()
                .map(|&m| draw_floating_in(56, IconState::Idle, Some(MicPart::Mic), m, &[], lang))
                .collect();
            assert_ne!(drawn[0].data(), drawn[1].data(), "{lang:?}");
            assert_ne!(drawn[1].data(), drawn[2].data(), "{lang:?}");
            assert_ne!(drawn[0].data(), drawn[2].data(), "{lang:?}");
        }
    }

    #[test]
    fn the_normal_mode_badge_follows_the_ui_language() {
        let normal = |lang| draw_floating_in(56, IconState::Idle, Some(MicPart::Mic), InputMode::Normal, &[], lang);
        // あ in Japanese, a globe in English; the other modes do not change with the language.
        assert_ne!(normal(Lang::Ja).data(), normal(Lang::En).data());
        for mode in [InputMode::En, InputMode::Kana] {
            let drawn = |lang| draw_floating_in(56, IconState::Idle, Some(MicPart::Mic), mode, &[], lang);
            assert_eq!(drawn(Lang::Ja).data(), drawn(Lang::En).data(), "{mode:?}");
        }
    }

    #[test]
    fn the_floating_window_has_the_mic_in_the_middle_and_the_rings_around_it() {
        let quiet = draw_floating(56, IconState::Recording, None, InputMode::Normal, &[]);
        // The mic (40 px, 8 px in) is orange left of its glyph; the window's edge is empty.
        let c = quiet.pixel(8 + 40 * 3 / 10, 28).unwrap().demultiply();
        assert_eq!((c.red(), c.green(), c.blue()), RECORDING_RGB);
        assert_eq!(quiet.pixel(1, 28).unwrap().alpha(), 0);
        // A ring near the window's edge.
        let rippling = draw_floating(56, IconState::Recording, None, InputMode::Normal, &[(1.0, 0.7)]);
        let edge = rippling.pixel((56.0 * 0.02) as u32 + 1, 28).unwrap();
        assert!(edge.alpha() > 0, "no ring at the edge");
    }

    #[test]
    fn recording_is_orange() {
        let pm = draw_icon(40, IconState::Recording, false);
        let c = center(&pm);
        assert_eq!((c.red(), c.green(), c.blue()), RECORDING_RGB);
        assert_eq!(c.alpha(), 255);
    }

    /// Where the glyph is: the fully white pixels.
    fn glyph(pm: &Pixmap) -> Vec<bool> {
        pm.pixels().iter().map(|p| p.demultiply() == tiny_skia::ColorU8::from_rgba(255, 255, 255, 255)).collect()
    }

    #[test]
    fn recording_shows_a_stop_square_instead_of_the_mic() {
        let stop = draw_icon(40, IconState::Recording, false);
        assert_eq!(stop.pixel(20, 20).unwrap().demultiply(), tiny_skia::ColorU8::from_rgba(255, 255, 255, 255));
        // Below the square, where the mic has its stem, the disc shows through.
        let c = stop.pixel(20, 40 * 68 / 100).unwrap().demultiply();
        assert_eq!((c.red(), c.green(), c.blue()), RECORDING_RGB);
        assert_ne!(glyph(&stop), glyph(&draw_icon(40, IconState::Idle, true)));
    }

    #[test]
    fn the_tray_keeps_the_mic_while_recording() {
        let tray = draw_tray_recording(32);
        let c = center(&tray);
        assert_eq!((c.red(), c.green(), c.blue()), RECORDING_RGB);
        assert_eq!(glyph(&tray), glyph(&draw_icon(32, IconState::Idle, true)));
        assert_ne!(glyph(&tray), glyph(&draw_icon(32, IconState::Recording, true)));
    }

    #[test]
    fn idle_is_faint_until_hovered() {
        let idle = draw_icon(40, IconState::Idle, false);
        let a = center(&idle).alpha() as f32 / 255.0;
        assert!((a - IDLE_OPACITY).abs() < 0.02, "alpha {a}");
        let hovered = draw_icon(40, IconState::Idle, true);
        assert_eq!(center(&hovered).alpha(), 255);
    }

    #[test]
    fn done_is_green_and_corners_are_transparent() {
        let pm = draw_icon(40, IconState::Done, false);
        let c = pm.pixel(8, 20).unwrap().demultiply();
        assert_eq!((c.red(), c.green(), c.blue()), DONE_RGB);
        assert_eq!(pm.pixel(0, 0).unwrap().alpha(), 0);
    }

    #[test]
    fn converts_channel_order() {
        let pm = draw_icon(16, IconState::Recording, false);
        let bgra = to_premultiplied_bgra(&pm);
        let rgba = pm.data();
        assert_eq!(bgra.len(), rgba.len());
        assert_eq!((bgra[0], bgra[2]), (rgba[2], rgba[0]));
        assert_eq!(to_straight_rgba(&pm).len(), rgba.len());
    }

    fn contains_point(spans: &[(i32, i32, i32, i32)], x: i32, y: i32) -> bool {
        spans.iter().any(|&(sx, sy, sw, sh)| x >= sx && x < sx + sw && y >= sy && y < sy + sh)
    }

    #[test]
    fn shape_spans_keep_the_idle_mic_and_cut_the_transparent_corners() {
        let idle = draw_floating(80, IconState::Idle, None, InputMode::Normal, &[]);
        let spans = opaque_spans(&idle, 1, SHAPE_MIN_ALPHA);
        assert!(!spans.is_empty());
        assert!(contains_point(&spans, 40, 40), "center of the idle mic must stay visible");
        assert!(!contains_point(&spans, 0, 0), "top-left corner must be cut out");
        assert!(!contains_point(&spans, 79, 79), "bottom-right corner must be cut out");
    }

    #[test]
    fn shape_spans_scale_hidpi_pixmaps_to_logical_points() {
        let panel = draw_rounded_panel(200, 100, 20.0, (255, 255, 255, 250));
        let spans = opaque_spans(&panel, 2, SHAPE_MIN_ALPHA);
        assert!(contains_point(&spans, 50, 25));
        assert!(!contains_point(&spans, 0, 0), "rounded corner must be cut out");
        assert!(spans.iter().all(|&(x, y, w, h)| x + w <= 100 && y + h <= 50));
    }
}
