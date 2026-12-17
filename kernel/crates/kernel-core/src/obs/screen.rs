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

/// Gap above the hat, in pixels (one text row).
pub const LOGO_TOP: u32 = CELL_H;

/// Logo size and font cell as `u32` (all are small constants).
#[expect(
    clippy::cast_possible_truncation,
    reason = "LOGO_W is a small constant"
)]
const LOGO_WP: u32 = LOGO_W as u32;
#[expect(
    clippy::cast_possible_truncation,
    reason = "LOGO_H is a small constant"
)]
const LOGO_HP: u32 = LOGO_H as u32;
#[expect(
    clippy::cast_possible_truncation,
    reason = "the font cell is 8 pixels wide"
)]
const CELL_W: u32 = WIDTH as u32;
#[expect(
    clippy::cast_possible_truncation,
    reason = "the font cell is 13 pixels high"
)]
const CELL_H: u32 = HEIGHT as u32;

/// A pixel target of known size taking 0xRRGGBB values.
pub trait PixelSink {
    /// Width and height in pixels.
    fn size(&self) -> (u32, u32);
    /// Set one pixel; callers stay inside `size()`.
    fn put(&mut self, x: u32, y: u32, rgb: u32);
    /// Fill `rw` x `rh` pixels from (`x`, `y`). Callers stay inside `size()`
    /// (`x + rw <= width`, `y + rh <= height`). The default calls [`put`]
    /// per pixel.
    ///
    /// [`put`]: PixelSink::put
    fn fill_rect(&mut self, x: u32, y: u32, rw: u32, rh: u32, rgb: u32) {
        for py in y..y.saturating_add(rh) {
            for px in x..x.saturating_add(rw) {
                self.put(px, py, rgb);
            }
        }
    }
}

/// Logo scale for a `w` x `h` screen: the hat is at most a quarter of the
/// height and never wider than the screen, and at least 1.
#[must_use]
pub fn logo_scale(w: u32, h: u32) -> u32 {
    (h / 4 / LOGO_HP).min(w / LOGO_WP).max(1)
}

/// Draw the panic screen: hat logo ([`LOGO_TOP`] pixels from the top, centred,
/// scaled by [`logo_scale`]), title, then `record_text` wrapped and clipped.
///
/// All position arithmetic saturates, so any sink size is safe; what falls
/// outside the sink is clipped.
pub fn draw_panic(sink: &mut impl PixelSink, record_text: &[u8]) {
    let (w, h) = sink.size();
    if w == 0 || h == 0 {
        return;
    }
    fill(sink, 0, 0, w, h, BG);
    let scale = logo_scale(w, h);
    let logo_w = LOGO_WP.saturating_mul(scale);
    let logo_x = w.saturating_sub(logo_w) / 2;
    for ly_u in 0..LOGO_HP {
        for lx_u in 0..LOGO_WP {
            let idx = LOGO[(ly_u * LOGO_WP + lx_u) as usize];
            if idx == 0 {
                continue;
            }
            let rgb = PALETTE[usize::from(idx) - 1];
            let x = logo_x.saturating_add(lx_u.saturating_mul(scale));
            let y = LOGO_TOP.saturating_add(ly_u.saturating_mul(scale));
            fill(sink, x, y, scale, scale, rgb);
        }
    }

    let (cell_w, cell_h) = (CELL_W, CELL_H);
    let margin = if w >= 5 * cell_w { 2 * cell_w } else { 0 };
    let title_scale = if w >= 800 { 2 } else { 1 };
    let mut y = LOGO_HP
        .saturating_mul(scale)
        .saturating_add(LOGO_TOP)
        .saturating_add(cell_h);
    let title_w = u32::try_from(TITLE_TEXT.len())
        .unwrap_or(0)
        .saturating_mul(cell_w)
        .saturating_mul(title_scale);
    let mut tx = w.saturating_sub(title_w) / 2;
    for &b in TITLE_TEXT {
        glyph(sink, tx, y, b, title_scale, TITLE);
        tx = tx.saturating_add(cell_w * title_scale);
    }
    y = y.saturating_add(cell_h * title_scale + cell_h);

    let cols = (w.saturating_sub(2 * margin) / cell_w).max(1);
    let (mut col, mut x) = (0_u32, margin);
    for &b in record_text {
        if y >= h {
            break;
        }
        if b == b'\n' {
            col = 0;
            x = margin;
            y = y.saturating_add(cell_h);
            continue;
        }
        if col >= cols {
            col = 0;
            x = margin;
            y = y.saturating_add(cell_h);
            if y >= h {
                break;
            }
        }
        glyph(sink, x, y, b, 1, TEXT);
        col += 1;
        x = x.saturating_add(cell_w);
    }
}

/// Fill a rectangle, clipped to the sink.
fn fill(sink: &mut impl PixelSink, x: u32, y: u32, rw: u32, rh: u32, rgb: u32) {
    let (w, h) = sink.size();
    if x >= w || y >= h {
        return;
    }
    let rw = rw.min(w - x);
    let rh = rh.min(h - y);
    if rw > 0 && rh > 0 {
        sink.fill_rect(x, y, rw, rh, rgb);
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
                fill(
                    sink,
                    x.saturating_add(gx_u * scale),
                    y.saturating_add(gy_u * scale),
                    scale,
                    scale,
                    rgb,
                );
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
            let scale = logo_scale(w, h);
            let (lw, lh) = (LOGO_WP * scale, LOGO_HP * scale);
            let (x0, y0) = ((w - lw) / 2, LOGO_TOP);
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
        let (w, h) = (1024, 768);
        let mut s = VecSink::new(w, h);
        draw_panic(&mut s, &vec![b'x'; 20000]);
        // Layout as `draw_panic` computes it.
        let margin = 2 * CELL_W;
        let cols = (w - 2 * margin) / CELL_W;
        let top = LOGO_TOP + LOGO_HP * logo_scale(w, h) + CELL_H + 2 * CELL_H + CELL_H;
        let text_cols = |y0: u32| -> Vec<u32> {
            (y0..y0 + CELL_H)
                .flat_map(|y| (0..w).map(move |x| (x, y)))
                .filter(|&(x, y)| s.px[(y * w + x) as usize] == TEXT)
                .map(|(x, _)| x)
                .collect()
        };
        // Text stays between the margins, and the first line uses every column.
        for y in top..h {
            for x in (0..margin).chain(margin + cols * CELL_W..w) {
                assert_ne!(s.px[(y * w + x) as usize], TEXT, "text at ({x},{y})");
            }
        }
        let first = text_cols(top);
        assert!(
            first.iter().any(|&x| x < margin + CELL_W),
            "first column empty"
        );
        assert!(
            first.iter().any(|&x| x >= margin + (cols - 1) * CELL_W),
            "last column empty"
        );
        // It wraps onto the next line and fills to the last whole line.
        assert!(!text_cols(top + CELL_H).is_empty(), "no wrapped line");
        let last = top + (h - top) / CELL_H * CELL_H - CELL_H;
        assert!(
            !text_cols(last).is_empty(),
            "text does not reach row {last}"
        );
        // A short record draws far less text.
        let mut s2 = VecSink::new(w, h);
        draw_panic(&mut s2, b"\x01\xff\n\n\n");
        assert!(s.count(TEXT) > s2.count(TEXT));
    }

    /// Checks every fill against its size without storing pixels, so the
    /// biggest possible sink costs only the drawn rectangles.
    struct RectSink {
        w: u32,
        h: u32,
        rects: usize,
    }

    impl PixelSink for RectSink {
        fn size(&self) -> (u32, u32) {
            (self.w, self.h)
        }
        fn put(&mut self, x: u32, y: u32, rgb: u32) {
            self.fill_rect(x, y, 1, 1, rgb);
        }
        fn fill_rect(&mut self, x: u32, y: u32, rw: u32, rh: u32, _: u32) {
            assert!(rw > 0 && rh > 0);
            assert!(u64::from(x) + u64::from(rw) <= u64::from(self.w));
            assert!(u64::from(y) + u64::from(rh) <= u64::from(self.h));
            self.rects += 1;
        }
    }

    #[test]
    fn huge_sinks_do_not_overflow() {
        for (w, h) in [
            (u32::MAX, u32::MAX),
            (u32::MAX, LOGO_TOP + 1),
            (1, u32::MAX),
            (u32::MAX - 1, 40_000),
        ] {
            let mut s = RectSink { w, h, rects: 0 };
            draw_panic(&mut s, b"HATOS1 kind=panic\nmsg=boom\nbt=0x1\n");
            assert!(s.rects > 1, "{w}x{h} drew only the background");
        }
    }

    #[test]
    fn logo_scale_fits_height_and_width() {
        assert_eq!(logo_scale(1024, 768), 768 / 4 / LOGO_HP);
        assert_eq!(logo_scale(1920, 1080), 1080 / 4 / LOGO_HP);
        // Narrow screen: the hat never gets wider than the screen.
        assert!(LOGO_WP * logo_scale(200, 4000) <= 200);
        assert_eq!(logo_scale(10, 10), 1);
    }

    /// Writes the panic screen at 1024x768 and 1920x1080 as PPM files for a
    /// visual check: `cargo test -p kernel-core render_panic_screens --
    /// --ignored`. Files go to `$HATOS_PANIC_SCREEN_DIR` (default: the
    /// system temporary directory).
    #[test]
    #[ignore = "writes image files for a visual check"]
    fn render_panic_screens() {
        use std::io::Write as _;
        let dir = std::env::var_os("HATOS_PANIC_SCREEN_DIR")
            .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
        let record = b"HATOS1 kind=panic sev=fatal cpu=0 pid=0 tid=0 t=12345 comm=kernel\n\
            msg=hatos.test=panic\nloc=crates/hatos-kernel/src/aarch64_main.rs:137\n\
            build=00112233aabbccdd\nbt=0xffffff80000ca048\nbt=0xffffff80000c1234\n";
        for (w, h) in [(1024, 768), (1920, 1080)] {
            let mut s = VecSink::new(w, h);
            draw_panic(&mut s, record);
            let path = dir.join(format!("panic-screen-{w}x{h}.ppm"));
            let mut f = std::fs::File::create(&path).unwrap();
            write!(f, "P6\n{w} {h}\n255\n").unwrap();
            for p in &s.px {
                f.write_all(&p.to_be_bytes()[1..]).unwrap();
            }
            println!("wrote {}", path.display());
        }
    }

    #[test]
    fn logo_has_transparent_corner_and_opaque_centre() {
        assert_eq!(LOGO[0], 0);
        assert!(LOGO[LOGO_H / 2 * LOGO_W + LOGO_W / 2] != 0);
        assert!(LOGO.iter().all(|&i| usize::from(i) <= PALETTE.len()));
    }
}
