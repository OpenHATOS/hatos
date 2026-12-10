//! UEFI GOP framebuffer text console that mirrors the serial log.
//!
//! The framebuffer must sit below 4 GiB, which the kernel's identity map covers.
//! Output is white on black, so the 32-bit pixel channel order does not matter.
use super::font::{GLYPHS, HEIGHT, WIDTH};
use core::ptr::addr_of_mut;

const GOP_GUID: [u8; 16] = [
    0xde, 0xa9, 0x42, 0x90, 0xdc, 0x23, 0x38, 0x4a, 0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a,
];
const FOUR_GIB: u64 = 1 << 32;
const WHITE: u32 = 0x00ff_ffff;

struct Console {
    base: *mut u32,
    width: usize,
    height: usize,
    stride: usize,
    column: usize,
    row: usize,
}

static mut CONSOLE: Option<Console> = None;

type LocateProtocol = unsafe extern "efiapi" fn(*const u8, usize, *mut usize) -> usize;

/// Finds the Graphics Output Protocol and prepares the console.
///
/// # Safety
/// `boot_services` must point to a live EFI_BOOT_SERVICES table.
pub unsafe fn init(boot_services: *const usize) {
    // SAFETY: LocateProtocol is function index 37 after the 24-byte header.
    let locate: LocateProtocol = unsafe { core::mem::transmute(boot_services.add(40).read()) };
    let mut protocol = 0usize;
    // SAFETY: The GUID and output slot outlive the call.
    if unsafe { locate(GOP_GUID.as_ptr(), 0, &raw mut protocol) } != 0 || protocol == 0 {
        return;
    }
    // SAFETY: EFI_GRAPHICS_OUTPUT_PROTOCOL has its Mode pointer at byte 24.
    let mode = unsafe { ((protocol as *const usize).add(3)).read() } as *const u32;
    if mode.is_null() {
        return;
    }
    // SAFETY: EFI_GRAPHICS_OUTPUT_PROTOCOL_MODE: MaxMode, Mode, Info*, SizeOfInfo,
    // FrameBufferBase (u64 at byte 24). Info: Version, Horizontal, Vertical,
    // PixelFormat, PixelInformation[4], PixelsPerScanLine.
    let (info, base) = unsafe {
        (
            (mode.add(2) as *const usize).read() as *const u32,
            (mode.add(6) as *const u64).read(),
        )
    };
    if info.is_null() || base == 0 || base >= FOUR_GIB {
        return;
    }
    // SAFETY: info points at EFI_GRAPHICS_OUTPUT_MODE_INFORMATION.
    let (width, height, format, stride) = unsafe {
        (
            info.add(1).read() as usize,
            info.add(2).read() as usize,
            info.add(3).read(),
            info.add(8).read() as usize,
        )
    };
    // Only the RGBX and BGRX 32-bit formats are supported.
    if format > 1 || width < WIDTH || height < HEIGHT || stride < width {
        return;
    }
    let console = Console {
        base: base as *mut u32,
        width,
        height,
        stride,
        column: 0,
        row: 0,
    };
    console.clear();
    // SAFETY: Single CPU, and called before any other console use.
    unsafe { *addr_of_mut!(CONSOLE) = Some(console) };
}

/// Stops drawing the log, once a display server owns the screen.
pub fn disable() {
    // SAFETY: Single CPU; the console is not in use during this call.
    unsafe { *addr_of_mut!(CONSOLE) = None };
}

impl Console {
    fn clear(&self) {
        for y in 0..self.height {
            for x in 0..self.width {
                // SAFETY: Within the GOP framebuffer reported by the firmware.
                unsafe { self.base.add(y * self.stride + x).write_volatile(0) };
            }
        }
    }

    /// Blanks one text row.
    fn clear_row(&self, row: usize) {
        for y in row * HEIGHT..((row + 1) * HEIGHT).min(self.height) {
            for x in 0..self.width {
                // SAFETY: Inside the framebuffer.
                unsafe { self.base.add(y * self.stride + x).write_volatile(0) };
            }
        }
    }

    /// Moves to the next row, wrapping to the top at the bottom of the screen.
    /// The log does not scroll: reading video memory back is very slow on real
    /// hardware (about a second per line at 1920x1080). The row after the
    /// newest line is blank, which marks where the log currently ends.
    fn newline(&mut self) {
        self.column = 0;
        self.row += 1;
        if (self.row + 1) * HEIGHT > self.height {
            self.row = 0;
        }
        self.clear_row(self.row);
        if (self.row + 2) * HEIGHT <= self.height {
            self.clear_row(self.row + 1);
        }
    }

    fn put(&mut self, byte: u8) {
        match byte {
            b'\n' => self.newline(),
            b'\r' => self.column = 0,
            _ => {
                if (self.column + 1) * WIDTH > self.width {
                    self.newline();
                }
                let glyph = match byte {
                    0x20..=0x7e => &GLYPHS[usize::from(byte - 0x20)],
                    _ => &GLYPHS[usize::from(b'?' - 0x20)],
                };
                for (line, bits) in glyph.iter().enumerate() {
                    for x in 0..WIDTH {
                        let pixel = if bits & (0x80 >> x) != 0 { WHITE } else { 0 };
                        let offset =
                            (self.row * HEIGHT + line) * self.stride + self.column * WIDTH + x;
                        // SAFETY: Row and column are bounds-checked above.
                        unsafe { self.base.add(offset).write_volatile(pixel) };
                    }
                }
                self.column += 1;
            }
        }
    }
}

/// Mirrors one serial byte to the screen when a framebuffer exists.
pub fn put(byte: u8) {
    // SAFETY: The kernel runs on one CPU and this is not called from interrupts.
    if let Some(console) = unsafe { (*addr_of_mut!(CONSOLE)).as_mut() } {
        console.put(byte);
    }
}
