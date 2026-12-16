//! Small ASCII console for the 1024x768 RGB565 recovery display.
use crate::{
    font::{GLYPHS, HEIGHT, WIDTH},
    hid::{InputEvent, ev_type::EV_KEY},
};

const COLS: usize = 1024 / WIDTH;
const ROWS: usize = 768 / HEIGHT;
const LINE: usize = 256;

/// Use the final console selection. The direct Pi SD image requests serial
/// after tty1, whereas graphical QEMU explicitly selects only tty1.
#[must_use]
pub fn use_keyboard(cmdline: &str, keyboard_present: bool) -> bool {
    keyboard_present
        && cmdline
            .split_ascii_whitespace()
            .rev()
            .find_map(|arg| arg.strip_prefix("console="))
            == Some("tty1")
}

/// Text and pending USB input, entirely independent of the serial console.
pub struct Console {
    cells: [[u8; COLS]; ROWS],
    dirty: [bool; ROWS],
    row: usize,
    col: usize,
    modifiers: u8,
    input: [u8; LINE],
    len: usize,
    ready: bool,
}

impl Console {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            cells: [[b' '; COLS]; ROWS],
            dirty: [true; ROWS],
            row: 0,
            col: 0,
            modifiers: 0,
            input: [0; LINE],
            len: 0,
            ready: false,
        }
    }

    fn newline(&mut self) {
        self.col = 0;
        if self.row + 1 < ROWS {
            self.row += 1;
        } else {
            self.cells.rotate_left(1);
            self.cells[self.row].fill(b' ');
            self.dirty.fill(true);
        }
    }

    fn put(&mut self, byte: u8) {
        if self.col == COLS {
            self.newline();
        }
        self.cells[self.row][self.col] = byte;
        self.dirty[self.row] = true;
        self.col += 1;
    }

    pub fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            match b {
                b'\n' => self.newline(),
                b'\r' => self.col = 0,
                b'\t' => {
                    for _ in 0..8 - self.col % 8 {
                        self.put(b' ');
                    }
                }
                b' '..=b'~' => self.put(b),
                0xc0.. => self.put(b'?'),
                _ => {}
            }
        }
    }

    /// Supply only modified scan lines. The driver applies the hardware pitch.
    pub fn flush(&mut self, mut draw: impl FnMut(usize, &[u8])) {
        let mut pixels = [0_u8; COLS * WIDTH * 2];
        for (row, dirty) in self.dirty.iter_mut().enumerate() {
            if !*dirty {
                continue;
            }
            for (y, ()) in [(); HEIGHT].into_iter().enumerate() {
                for (cell, &b) in pixels
                    .as_chunks_mut::<{ WIDTH * 2 }>()
                    .0
                    .iter_mut()
                    .zip(&self.cells[row])
                {
                    let bits = GLYPHS[usize::from(b - b' ')][y];
                    for (x, pixel) in cell.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                        pixel.fill(if bits & (0x80 >> x) == 0 { 0 } else { 255 });
                    }
                }
                draw(row * HEIGHT + y, &pixels);
            }
            *dirty = false;
        }
    }

    fn erase(&mut self) {
        if self.len == 0 {
            return;
        }
        self.len -= 1;
        if self.col == 0 && self.row > 0 {
            self.row -= 1;
            self.col = COLS;
        }
        self.col = self.col.saturating_sub(1);
        self.cells[self.row][self.col] = b' ';
        self.dirty[self.row] = true;
    }

    #[must_use]
    pub const fn readable(&self) -> bool {
        self.ready
    }

    /// Stop consuming events once a line is complete, until the reader drains it.
    pub fn key(&mut self, event: InputEvent) {
        if self.ready || event.kind != EV_KEY {
            return;
        }
        let mask = match event.code {
            42 => 1,
            54 => 2,
            29 => 4,
            97 => 8,
            _ => 0,
        };
        if event.value == 0 {
            self.modifiers &= !mask;
            return;
        }
        self.modifiers |= mask;
        if self.modifiers & 0b1100 != 0 {
            if event.code == 22 {
                // Ctrl-U
                while self.len > 0 {
                    self.erase();
                }
            }
            return;
        }
        match event.code {
            14 => self.erase(),
            28 | 96 => {
                self.input[self.len] = b'\n';
                self.len += 1;
                self.ready = true;
                self.newline();
            }
            code if self.len < LINE - 1 => {
                if let Some(b) = printable(code, self.modifiers & 3 != 0) {
                    self.input[self.len] = b;
                    self.len += 1;
                    self.put(b);
                }
            }
            _ => {}
        }
    }

    pub fn read(&mut self, dst: &mut [u8]) -> usize {
        if !self.ready {
            return 0;
        }
        let n = self.len.min(dst.len());
        dst[..n].copy_from_slice(&self.input[..n]);
        self.input.copy_within(n..self.len, 0);
        self.len -= n;
        self.ready = self.len != 0;
        n
    }
}

impl Default for Console {
    fn default() -> Self {
        Self::new()
    }
}

fn printable(code: u16, shift: bool) -> Option<u8> {
    // US evdev layout, grouped by contiguous runs of key codes.
    let (start, plain, shifted): (u16, &[u8], &[u8]) = match code {
        2..=13 => (2, b"1234567890-=", b"!@#$%^&*()_+"),
        16..=27 => (16, b"qwertyuiop[]", b"QWERTYUIOP{}"),
        30..=41 => (30, b"asdfghjkl;'`", b"ASDFGHJKL:\"~"),
        43..=53 => (43, b"\\zxcvbnm,./", b"|ZXCVBNM<>?"),
        57 => return Some(b' '),
        _ => return None,
    };
    Some((if shift { shifted } else { plain })[usize::from(code - start)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_console_wins_and_missing_keyboard_preserves_serial() {
        assert!(!use_keyboard("", true));
        assert!(!use_keyboard("console=tty1", false));
        assert!(!use_keyboard("console=tty1 console=ttyAMA0,115200", true));
        assert!(!use_keyboard("other.console=tty1", true));
        assert!(use_keyboard(
            "console=ttyAMA0,115200 console=tty1 rdinit=/init",
            true
        ));
    }

    fn press(console: &mut Console, keys: &[u16]) {
        for &key in keys {
            console.key(InputEvent::new(0, EV_KEY, key, 1));
        }
    }

    #[test]
    fn edits_echo_and_short_reads() {
        let mut console = Console::new();
        let mut buf = [0; 3];
        console.write(b"hatos> ");
        press(&mut console, &[30, 29, 22]);
        console.key(InputEvent::new(0, EV_KEY, 29, 0));
        press(&mut console, &[53, 48, 23, 49, 57, 42, 54]);
        console.key(InputEvent::new(0, EV_KEY, 42, 0));
        press(&mut console, &[2, 14, 30]);
        assert_eq!(console.read(&mut buf), 0);
        assert_eq!(&console.cells[0][..13], b"hatos> /bin A");
        press(&mut console, &[28, 30]);
        assert!(console.readable());
        assert_eq!(console.read(&mut buf), 3);
        assert_eq!(&buf, b"/bi");
        assert_eq!(console.read(&mut buf), 3);
        assert_eq!(&buf, b"n A");
        assert_eq!(console.read(&mut buf), 1);
        assert_eq!(buf[0], b'\n');
        assert!(!console.readable());
    }

    #[test]
    fn long_lines_wrap_and_reserve_newline() {
        let mut console = Console::new();
        console.key(InputEvent::new(0, 0, 30, 1));
        press(&mut console, &[14, 1]);
        press(&mut console, &[30; COLS + 1]);
        press(&mut console, &[14, 14]);
        assert_eq!(console.cells[0][COLS - 1], b' ');
        press(&mut console, &[30; LINE]);
        press(&mut console, &[96]);
        let mut buf = [0; LINE];
        assert_eq!(console.read(&mut buf), LINE);
        assert_eq!(buf[LINE - 1], b'\n');
        assert_eq!(buf[..LINE - 1], [b'a'; LINE - 1]);
    }

    #[test]
    fn renders_only_dirty_rows_and_scrolls() {
        let mut console = Console::default();
        console.write(b"first\nA\tx\ry");
        let mut lines = 0;
        console.flush(|y, pixels| {
            assert_eq!(pixels.len(), 2048);
            if y / HEIGHT == 1 {
                let glyph = GLYPHS[usize::from(b'y' - b' ')][y % HEIGHT];
                for x in 0..WIDTH {
                    let byte = if glyph & (128 >> x) != 0 { 255 } else { 0 };
                    assert_eq!(&pixels[2 * x..2 * x + 2], &[byte; 2]);
                }
            }
            lines += 1;
        });
        assert_eq!(lines, ROWS * HEIGHT);
        console.flush(|_, _| panic!("unchanged"));
        console.write("—".as_bytes());
        console.flush(|y, _| assert_eq!(y / HEIGHT, 1));
        console.write(&[b'\n'; ROWS - 1]);
        assert_eq!(&console.cells[0][..9], b"y?      x");
        assert!(console.dirty.iter().all(|d| *d));
    }
}
