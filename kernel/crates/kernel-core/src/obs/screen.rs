//! Panic-screen layout: dark background, HATOS hat, title and record text.
//!
//! Draws through [`PixelSink`] with 0xRRGGBB pixels; format conversion belongs
//! to the arch sink. Never allocates and never calls `put` outside `size()`.

use super::logo_data::{LOGO, LOGO_H, LOGO_W, PALETTE};
use crate::font::{GLYPHS, HEIGHT, WIDTH};

/// Background colour.
const BG: u32 = 0x10_1828;
/// Title colour.
const TITLE: u32 = 0xFF_FFFF;
/// Record text colour.
const TEXT: u32 = 0xE6_E6E6;
/// Title string.
const TITLE_TEXT: &[u8] = b"HATOS kernel panic";

/// Logo size and font cell as `u32` (all are small constants).
#[allow(clippy::cast_possible_truncation)]
const LOGO_WP: u32 = LOGO_W as u32;
#[allow(clippy::cast_possible_truncation)]
const LOGO_HP: u32 = LOGO_H as u32;
#[allow(clippy::cast_possible_truncation)]
const CELL_W: u32 = WIDTH as u32;
#[allow(clippy::cast_possible_truncation)]
const CELL_H: u32 = HEIGHT as u32;

/// A pixel target of known size taking 0xRRGGBB values.
pub trait PixelSink {
    /// Width and height in pixels.
    fn size(&self) -> (u32, u32);
    /// Set one pixel; callers stay inside `size()`.
    fn put(&mut self, x: u32, y: u32, rgb: u32);
}

/// Draw the panic screen: hat logo, title, then `record_text` wrapped and clipped.
pub fn draw_panic(sink: &mut impl PixelSink, record_text: &[u8]) {
    let (w, h) = sink.size();
    if w == 0 || h == 0 {
        return;
    }
    for y in 0..h {
        for x in 0..w {
            sink.put(x, y, BG);
        }
    }
    let scale = (h / 5 / LOGO_HP).max(1);
    let logo_w = LOGO_WP * scale;
    let logo_x = w.saturating_sub(logo_w) / 2;
    for ly_u in 0..LOGO_HP {
        for lx_u in 0..LOGO_WP {
            let idx = LOGO[(ly_u * LOGO_WP + lx_u) as usize];
            if idx == 0 {
                continue;
            }
            let rgb = PALETTE[usize::from(idx) - 1];
            fill(sink, logo_x + lx_u * scale, ly_u * scale, scale, scale, rgb);
        }
    }

    let (cell_w, cell_h) = (CELL_W, CELL_H);
    let margin = if w >= 5 * cell_w { 2 * cell_w } else { 0 };
    let title_scale = if w >= 800 { 2 } else { 1 };
    let mut y = LOGO_HP * scale + cell_h;
    let title_w = u32::try_from(TITLE_TEXT.len()).unwrap_or(0) * cell_w * title_scale;
    let title_x = w.saturating_sub(title_w) / 2;
    let mut tx = title_x;
    for &b in TITLE_TEXT {
        glyph(sink, tx, y, b, title_scale, TITLE);
        tx += cell_w * title_scale;
    }
    y += cell_h * title_scale + cell_h;

    let cols = (w.saturating_sub(2 * margin) / cell_w).max(1);
    let (mut col, mut x) = (0_u32, margin);
    for &b in record_text {
        if y >= h {
            break;
        }
        if b == b'\n' {
            col = 0;
            x = margin;
            y += cell_h;
            continue;
        }
        if col >= cols {
            col = 0;
            x = margin;
            y += cell_h;
            if y >= h {
                break;
            }
        }
        glyph(sink, x, y, b, 1, TEXT);
        col += 1;
        x += cell_w;
    }
}

/// Fill a rectangle, clipped to the sink.
fn fill(sink: &mut impl PixelSink, x: u32, y: u32, rw: u32, rh: u32, rgb: u32) {
    let (w, h) = sink.size();
    for py in y..y.saturating_add(rh).min(h) {
        for px in x..x.saturating_add(rw).min(w) {
            sink.put(px, py, rgb);
        }
    }
}

/// Draw one glyph at integer `scale`; non-printable bytes draw as `?`.
fn glyph(sink: &mut impl PixelSink, x: u32, y: u32, byte: u8, scale: u32, rgb: u32) {
    let ch = if (b' '..=b'~').contains(&byte) {
        byte
    } else {
        b'?'
    };
    let rows = &GLYPHS[usize::from(ch - b' ')];
    for (gy_u, bits) in (0_u32..).zip(rows.iter()) {
        for gx_u in 0..CELL_W {
            if bits & (0x80_u8 >> gx_u) != 0 {
                fill(sink, x + gx_u * scale, y + gy_u * scale, scale, scale, rgb);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct VecSink {
        w: u32,
        h: u32,
        px: Vec<u32>,
    }

    impl VecSink {
        fn new(w: u32, h: u32) -> Self {
            Self {
                w,
                h,
                px: vec![0; (w * h) as usize],
            }
        }
        fn count(&self, c: u32) -> usize {
            self.px.iter().filter(|&&p| p == c).count()
        }
    }

    impl PixelSink for VecSink {
        fn size(&self) -> (u32, u32) {
            (self.w, self.h)
        }
        fn put(&mut self, x: u32, y: u32, rgb: u32) {
            assert!(
                x < self.w && y < self.h,
                "put({x},{y}) outside {}x{}",
                self.w,
                self.h
            );
            self.px[(y * self.w + x) as usize] = rgb;
        }
    }

    #[test]
    fn draws_inside_bounds_for_1024x768_and_1920x1080() {
        for (w, h) in [(1024, 768), (1920, 1080)] {
            let mut s = VecSink::new(w, h);
            draw_panic(&mut s, b"panic: oops\nsecond line");
            assert_eq!(s.px[0], BG);
            assert!(s.count(TITLE) >= 200, "title pixels at {w}x{h}");
            assert!(s.count(TEXT) > 0);
            // A pixel inside the hat body: centre of the logo, scaled.
            let scale = (h / 5 / LOGO_HP).max(1);
            let (lw, lh) = (LOGO_WP * scale, LOGO_HP * scale);
            let (x0, y0) = ((w - lw) / 2, 0);
            let p = s.px[((y0 + lh / 2) * w + x0 + lw / 2) as usize];
            assert_ne!(p, BG);
        }
    }

    #[test]
    fn tiny_sink_does_not_panic() {
        let mut s = VecSink::new(64, 64);
        draw_panic(&mut s, b"a long record that must wrap and clip safely");
    }

    #[test]
    fn zero_sized_sink_is_a_noop() {
        for (w, h) in [(0, 0), (0, 10), (10, 0)] {
            let mut s = VecSink::new(w, h);
            draw_panic(&mut s, b"x");
        }
    }

    #[test]
    fn long_record_wraps_and_clips() {
        let mut s = VecSink::new(1024, 768);
        let long = vec![b'x'; 20000];
        draw_panic(&mut s, &long);
        let mut s2 = VecSink::new(1024, 768);
        draw_panic(&mut s2, b"\x01\xff\n\n\n");
        assert!(s.count(TEXT) > s2.count(TEXT));
    }

    #[test]
    fn logo_has_transparent_corner_and_opaque_centre() {
        assert_eq!(LOGO[0], 0);
        assert!(LOGO[LOGO_H / 2 * LOGO_W + LOGO_W / 2] != 0);
        assert!(LOGO.iter().all(|&i| usize::from(i) <= PALETTE.len()));
    }
}
