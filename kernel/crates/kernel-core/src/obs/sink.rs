//! Linear-framebuffer [`PixelSink`] implementations for the panic screen.
//!
//! The arch code hands over the raw framebuffer bytes and the geometry the
//! firmware reported; everything here is bounds-checked so a wrong or partial
//! geometry draws nothing (or less) instead of writing outside the buffer.

use super::screen::PixelSink;

/// Convert 0xRRGGBB to RGB565 (5 bits red, 6 green, 5 blue).
#[must_use]
pub const fn rgb565(rgb: u32) -> u16 {
    let r = (rgb >> 19) & 0x1f;
    let g = (rgb >> 10) & 0x3f;
    let b = (rgb >> 3) & 0x1f;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "each field is masked, so the packed value fits in 16 bits"
    )]
    let v = ((r << 11) | (g << 5) | b) as u16;
    v
}

/// A 16-bit RGB565 little-endian framebuffer (Raspberry Pi `VideoCore`, QEMU).
pub struct Rgb565Sink<'a> {
    buf: &'a mut [u8],
    width: u32,
    height: u32,
    pitch: usize,
}

impl<'a> Rgb565Sink<'a> {
    /// Wrap `buf` if the geometry is a usable RGB565 framebuffer.
    ///
    /// Returns `None` when `bpp` is not 16, a dimension is zero, `pitch` is
    /// shorter than a row, or `pitch * height` does not fit in `buf`.
    #[must_use]
    pub fn new(buf: &'a mut [u8], width: u32, height: u32, pitch: u32, bpp: u32) -> Option<Self> {
        if bpp != 16 || width == 0 || height == 0 {
            return None;
        }
        let pitch = usize::try_from(pitch).ok()?;
        let row = usize::try_from(width).ok()?.checked_mul(2)?;
        let need = pitch.checked_mul(usize::try_from(height).ok()?)?;
        if pitch < row || need > buf.len() {
            return None;
        }
        Some(Self {
            buf,
            width,
            height,
            pitch,
        })
    }
}

impl PixelSink for Rgb565Sink<'_> {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn put(&mut self, x: u32, y: u32, rgb: u32) {
        if x >= self.width || y >= self.height {
            return;
        }
        // x < width and y < height, both checked against the buffer in `new`.
        let at = y as usize * self.pitch + x as usize * 2;
        self.buf[at..at + 2].copy_from_slice(&rgb565(rgb).to_le_bytes());
    }
}

/// A 32-bit XRGB8888 little-endian framebuffer: bytes B, G, R, X per pixel
/// (UEFI GOP `PixelBlueGreenRedReserved8BitPerColor`, the x86-64 mini PC and
/// QEMU OVMF). The X byte is written as 0.
pub struct Xrgb8888Sink<'a> {
    buf: &'a mut [u8],
    width: u32,
    height: u32,
    pitch: usize,
}

impl<'a> Xrgb8888Sink<'a> {
    /// Wrap `buf` if the geometry is a usable 32-bit framebuffer.
    ///
    /// `pitch` is in bytes. Returns `None` when `bpp` is not 32, a dimension
    /// is zero, `pitch` is shorter than a row or not a multiple of 4, or
    /// `pitch * height` does not fit in `buf`.
    #[must_use]
    pub fn new(buf: &'a mut [u8], width: u32, height: u32, pitch: u32, bpp: u32) -> Option<Self> {
        if bpp != 32 || width == 0 || height == 0 || !pitch.is_multiple_of(4) {
            return None;
        }
        let pitch = usize::try_from(pitch).ok()?;
        let row = usize::try_from(width).ok()?.checked_mul(4)?;
        let need = pitch.checked_mul(usize::try_from(height).ok()?)?;
        if pitch < row || need > buf.len() {
            return None;
        }
        Some(Self {
            buf,
            width,
            height,
            pitch,
        })
    }
}

impl PixelSink for Xrgb8888Sink<'_> {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn put(&mut self, x: u32, y: u32, rgb: u32) {
        if x >= self.width || y >= self.height {
            return;
        }
        // x < width and y < height, both checked against the buffer in `new`.
        let at = y as usize * self.pitch + x as usize * 4;
        self.buf[at..at + 4].copy_from_slice(&(rgb & 0x00FF_FFFF).to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obs::screen::draw_panic;

    #[test]
    fn rgb565_packs_channels() {
        assert_eq!(rgb565(0xFF_FFFF), 0xFFFF);
        assert_eq!(rgb565(0), 0);
        assert_eq!(rgb565(0xFF_0000), 0xF800);
        assert_eq!(rgb565(0x00_FF00), 0x07E0);
        assert_eq!(rgb565(0x00_00FF), 0x001F);
        // Panic-screen background, same value `fb::init` clears to.
        assert_eq!(rgb565(0x10_1828), 0x10c5);
    }

    #[test]
    fn rejects_unknown_format_and_bad_geometry() {
        let mut buf = vec![0u8; 64];
        assert!(Rgb565Sink::new(&mut buf, 4, 4, 8, 32).is_none());
        assert!(Rgb565Sink::new(&mut buf, 0, 4, 8, 16).is_none());
        assert!(Rgb565Sink::new(&mut buf, 4, 0, 8, 16).is_none());
        assert!(Rgb565Sink::new(&mut buf, 4, 4, 6, 16).is_none());
        assert!(Rgb565Sink::new(&mut buf, 4, 9, 8, 16).is_none());
        assert!(Rgb565Sink::new(&mut buf, 4, 4, u32::MAX, 16).is_none());
        assert!(Rgb565Sink::new(&mut buf, 4, 8, 8, 16).is_some());
    }

    #[test]
    fn put_honours_pitch_and_clips() {
        // 2x2 pixels, 6-byte pitch (2 bytes of row padding).
        let mut buf = vec![0xAAu8; 12];
        let mut s = Rgb565Sink::new(&mut buf, 2, 2, 6, 16).unwrap();
        assert_eq!(s.size(), (2, 2));
        s.put(1, 1, 0xFF_FFFF);
        s.put(2, 0, 0xFF_FFFF);
        s.put(0, 2, 0xFF_FFFF);
        s.put(0, 0, 0x00_00FF);
        assert_eq!(
            buf,
            [
                0x1F, 0, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xFF, 0xFF, 0xAA, 0xAA
            ]
        );
    }

    #[test]
    fn draws_full_panic_screen_without_leaving_buffer() {
        let (w, h, pitch) = (320u32, 240u32, 648u32);
        let mut buf = vec![0u8; (pitch * h) as usize + 7];
        buf[(pitch * h) as usize..].fill(0x5A);
        let mut s = Rgb565Sink::new(&mut buf, w, h, pitch, 16).unwrap();
        draw_panic(&mut s, b"HATOS1 kind=panic sev=fatal\nmsg=x\nbt=0x1");
        // Row padding and the tail past pitch * height stay untouched.
        assert!(buf[(pitch * h) as usize..].iter().all(|&b| b == 0x5A));
        assert_eq!(&buf[640..648], &[0u8; 8]);
        let bg = rgb565(0x10_1828).to_le_bytes();
        assert_eq!(&buf[0..2], &bg);
        let fg = buf
            .as_chunks::<2>()
            .0
            .iter()
            .filter(|p| **p != bg && **p != [0, 0])
            .count();
        assert!(fg > 500, "only {fg} foreground pixels");
    }

    #[test]
    fn xrgb_rejects_unknown_format_and_bad_geometry() {
        let mut buf = vec![0u8; 128];
        assert!(Xrgb8888Sink::new(&mut buf, 4, 4, 16, 16).is_none());
        assert!(Xrgb8888Sink::new(&mut buf, 0, 4, 16, 32).is_none());
        assert!(Xrgb8888Sink::new(&mut buf, 4, 0, 16, 32).is_none());
        assert!(Xrgb8888Sink::new(&mut buf, 4, 4, 12, 32).is_none());
        assert!(Xrgb8888Sink::new(&mut buf, 4, 4, 18, 32).is_none());
        assert!(Xrgb8888Sink::new(&mut buf, 4, 9, 16, 32).is_none());
        assert!(Xrgb8888Sink::new(&mut buf, 4, 4, u32::MAX - 3, 32).is_none());
        assert!(Xrgb8888Sink::new(&mut buf, 4, 8, 16, 32).is_some());
    }

    #[test]
    fn xrgb_put_writes_bgrx_honours_pitch_and_clips() {
        // 2x2 pixels, 12-byte pitch (4 bytes of row padding).
        let mut buf = vec![0xAAu8; 24];
        let mut s = Xrgb8888Sink::new(&mut buf, 2, 2, 12, 32).unwrap();
        assert_eq!(s.size(), (2, 2));
        s.put(0, 0, 0x12_3456);
        s.put(1, 1, 0xFF_00_80);
        s.put(2, 0, 0xFF_FFFF);
        s.put(0, 2, 0xFF_FFFF);
        assert_eq!(&buf[0..4], &[0x56, 0x34, 0x12, 0]);
        assert_eq!(&buf[4..12], &[0xAA; 8]);
        assert_eq!(&buf[12..16], &[0xAA; 4]);
        assert_eq!(&buf[16..20], &[0x80, 0x00, 0xFF, 0]);
        assert_eq!(&buf[20..24], &[0xAA; 4]);
    }

    #[test]
    fn xrgb_draws_full_panic_screen_without_leaving_buffer() {
        let (w, h, pitch) = (320u32, 240u32, 1296u32);
        let mut buf = vec![0u8; (pitch * h) as usize + 9];
        buf[(pitch * h) as usize..].fill(0x5A);
        let mut s = Xrgb8888Sink::new(&mut buf, w, h, pitch, 32).unwrap();
        draw_panic(&mut s, b"HATOS1 kind=panic sev=fatal\nmsg=x\nbt=0x1");
        assert!(buf[(pitch * h) as usize..].iter().all(|&b| b == 0x5A));
        assert_eq!(&buf[1280..1296], &[0u8; 16]);
        let bg = [0x28, 0x18, 0x10, 0];
        assert_eq!(&buf[0..4], &bg);
        let fg = buf
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| **p != bg && **p != [0, 0, 0, 0])
            .count();
        assert!(fg > 500, "only {fg} foreground pixels");
    }
}
