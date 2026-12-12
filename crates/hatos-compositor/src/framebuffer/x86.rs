//! x86-64 Linux fbdev scanout for simpledrm and VESA.
use hatos_graphics::{FRAME_BYTES, HEIGHT, STRIDE, WIDTH};
use std::{
    fs::{File, OpenOptions},
    io,
    os::fd::AsRawFd,
    path::Path,
};

#[repr(C)]
#[derive(Default)]
struct FbFixed {
    id: [u8; 16],
    smem_start: usize,
    smem_len: u32,
    kind: u32,
    type_aux: u32,
    visual: u32,
    pan_steps: [u16; 3],
    line_length: u32,
    mmio_start: usize,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

#[repr(C)]
#[derive(Default, PartialEq)]
struct Bitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Default)]
struct FbVariable {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: Bitfield,
    green: Bitfield,
    blue: Bitfield,
    transparency: Bitfield,
    rest: [u32; 20],
}

struct Layout {
    width: usize,
    height: usize,
    pitch: usize,
    bytes_per_pixel: usize,
    size: usize,
    format: &'static str,
}

impl Layout {
    fn from_fbdev(fixed: &FbFixed, mode: &FbVariable) -> io::Result<Self> {
        let channel = |offset, length| Bitfield {
            offset,
            length,
            msb_right: 0,
        };
        let (format, bytes_per_pixel) = match mode.bits_per_pixel {
            32 if mode.red == channel(16, 8)
                && mode.green == channel(8, 8)
                && mode.blue == channel(0, 8) =>
            {
                ("XRGB8888", 4)
            }
            16 if mode.red == channel(11, 5)
                && mode.green == channel(5, 6)
                && mode.blue == channel(0, 5) =>
            {
                ("RGB565", 2)
            }
            _ => return Err(io::Error::other("unsupported fbdev pixel format")),
        };
        let width = mode.xres as usize;
        let height = mode.yres as usize;
        let pitch = fixed.line_length as usize;
        let size = pitch
            .checked_mul(height)
            .filter(|n| *n <= fixed.smem_len as usize);
        let size = size
            .filter(|_| {
                width > 0
                    && height > 0
                    && width <= 4096
                    && height <= 4096
                    && pitch >= width * bytes_per_pixel
                    && mode.xoffset == 0
                    && mode.yoffset == 0
                    && mode.grayscale == 0
                    && fixed.kind == 0
                    && fixed.visual == 2
            })
            .ok_or_else(|| {
                io::Error::other("unsupported OVMF framebuffer geometry or pixel format")
            })?;
        Ok(Self {
            width,
            height,
            pitch,
            bytes_per_pixel,
            size,
            format,
        })
    }
}

pub struct Framebuffer {
    _device: File,
    pub bytes: Vec<u8>,
    map: memmap2::MmapMut,
    layout: Layout,
}

impl Framebuffer {
    /// Open a Linux framebuffer for scaled RGB565 scanout.
    ///
    /// # Errors
    /// Returns an error for inaccessible devices, unsupported modes or mapping failures.
    #[expect(
        unsafe_code,
        reason = "Query Linux fbdev for the fixed and variable screen information"
    )]
    pub fn open(path: &Path) -> io::Result<Self> {
        unsafe extern "C" {
            fn ioctl(fd: i32, request: usize, ...) -> i32;
        }
        let device = OpenOptions::new().read(true).write(true).open(path)?;
        let mut fixed = FbFixed::default();
        let mut mode = FbVariable::default();
        // SAFETY: The two output objects have the matching Linux fbdev ioctl layouts.
        if unsafe {
            ioctl(device.as_raw_fd(), 0x4602, &raw mut fixed) < 0
                || ioctl(device.as_raw_fd(), 0x4600, &raw mut mode) < 0
        } {
            return Err(io::Error::last_os_error());
        }
        let layout = Layout::from_fbdev(&fixed, &mode)?;
        eprintln!(
            "FRAMEBUFFER: {}x{} {} pitch={} mapped={}",
            layout.width, layout.height, layout.format, layout.pitch, layout.size
        );
        Self::map(device, layout)
    }

    #[expect(unsafe_code, reason = "Map the validated visible framebuffer")]
    fn map(device: File, layout: Layout) -> io::Result<Self> {
        // SAFETY: The framebuffer device stays open and the visible size is
        // bounded by the driver's reported memory length.
        let map = unsafe {
            memmap2::MmapOptions::new()
                .len(layout.size)
                .map_mut(&device)?
        };
        Ok(Self {
            _device: device,
            bytes: vec![0; FRAME_BYTES],
            map,
            layout,
        })
    }

    /// Center a keyboard-only interface without distorting its aspect ratio.
    pub fn submit_fitted(&mut self) {
        let layout = &self.layout;
        let (width, height) = fit(layout.width, layout.height);
        let x = (layout.width - width) / 2;
        let y = (layout.height - height) / 2;
        let offset = x * layout.bytes_per_pixel + y * layout.pitch;
        // Clear only the letterbox, not the visible frame (which would flash).
        for (line, row) in self.map.chunks_exact_mut(layout.pitch).enumerate() {
            let row = &mut row[..layout.width * layout.bytes_per_pixel];
            if (y..y + height).contains(&line) {
                row[..x * layout.bytes_per_pixel].fill(0);
                row[(x + width) * layout.bytes_per_pixel..].fill(0);
            } else {
                row.fill(0);
            }
        }
        render(
            &self.bytes,
            &mut self.map[offset..],
            width,
            height,
            layout.pitch,
            layout.bytes_per_pixel,
        );
    }

    pub fn submit(&mut self) {
        render(
            &self.bytes,
            &mut self.map,
            self.layout.width,
            self.layout.height,
            self.layout.pitch,
            self.layout.bytes_per_pixel,
        );
    }
}

fn fit(width: usize, height: usize) -> (usize, usize) {
    (
        width.min(height * WIDTH / HEIGHT).max(1),
        height.min(width * HEIGHT / WIDTH).max(1),
    )
}

fn render(
    input: &[u8],
    output: &mut [u8],
    width: usize,
    height: usize,
    pitch: usize,
    bytes_per_pixel: usize,
) {
    for y in 0..height {
        let source = &input[y * HEIGHT / height * STRIDE..][..STRIDE];
        let row = &mut output[y * pitch..][..width * bytes_per_pixel];
        for (x, pixel) in row.chunks_exact_mut(bytes_per_pixel).enumerate() {
            let index = x * WIDTH / width * 2;
            let first = source[index];
            let second = source[index + 1];
            if bytes_per_pixel == 2 {
                pixel.copy_from_slice(&[first, second]);
            } else {
                let red = second >> 3;
                let green = ((second & 7) << 3) | (first >> 5);
                let blue = first & 31;
                pixel.copy_from_slice(&[
                    (blue << 3) | (blue >> 2),
                    (green << 2) | (green >> 4),
                    (red << 3) | (red >> 2),
                    0,
                ]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fitted_frames_clear_bars_but_leave_scanout_padding_alone() {
        for (width, height, left, top) in [(6, 3, 1, 0), (4, 5, 0, 1), (4, 3, 0, 0)] {
            let pitch = (width + 1) * 2;
            let size = pitch * height;
            let device = tempfile::tempfile().unwrap();
            device.set_len(size as u64).unwrap();
            let mut fb = Framebuffer::map(
                device,
                Layout {
                    width,
                    height,
                    pitch,
                    bytes_per_pixel: 2,
                    size,
                    format: "RGB565",
                },
            )
            .unwrap();
            fb.map.fill(0xaa);
            fb.bytes.fill(0xff);
            fb.submit_fitted();
            for (y, row) in fb.map.chunks_exact(pitch).enumerate() {
                for (x, &pixel) in row.as_chunks::<2>().0.iter().enumerate() {
                    let expected = if x == width {
                        0xaa
                    } else if (left..left + 4).contains(&x) && (top..top + 3).contains(&y) {
                        0xff
                    } else {
                        0
                    };
                    assert_eq!(pixel, [expected; 2], "({x}, {y}) on {width}x{height}");
                }
            }
        }
    }

    #[test]
    fn framebuffer_open_reports_non_fbdev_files() {
        let file = tempfile::NamedTempFile::new().unwrap();
        assert_eq!(
            Framebuffer::open(file.path()).err().unwrap().raw_os_error(),
            Some(rustix::io::Errno::NOTTY.raw_os_error())
        );
    }

    #[test]
    fn framebuffer_layout_rejects_short_rows_and_out_of_bounds_mappings() {
        let channel = |offset, length| Bitfield {
            offset,
            length,
            msb_right: 0,
        };
        let mut fixed = FbFixed {
            smem_len: 4800,
            line_length: 480,
            visual: 2,
            ..FbFixed::default()
        };
        let mut mode = FbVariable {
            xres: 100,
            yres: 10,
            bits_per_pixel: 32,
            red: channel(16, 8),
            green: channel(8, 8),
            blue: channel(0, 8),
            ..FbVariable::default()
        };
        assert_eq!(Layout::from_fbdev(&fixed, &mode).unwrap().size, 4800);
        fixed.smem_len -= 1;
        assert!(Layout::from_fbdev(&fixed, &mode).is_err());
        fixed.line_length = 399;
        assert!(Layout::from_fbdev(&fixed, &mode).is_err());

        mode.bits_per_pixel = 16;
        assert!(Layout::from_fbdev(&fixed, &mode).is_err());
        mode.red = channel(11, 5);
        mode.green = channel(5, 6);
        mode.blue = channel(0, 5);
        assert_eq!(
            Layout::from_fbdev(&fixed, &mode).unwrap().bytes_per_pixel,
            2
        );
        mode.xoffset = 1;
        assert!(Layout::from_fbdev(&fixed, &mode).is_err());
    }

    #[test]
    fn pixel_conversion_and_scaling_respect_the_scanout_pitch() {
        let mut input = vec![0; FRAME_BYTES];
        input[0..2].copy_from_slice(&0xf800_u16.to_le_bytes());
        let right = WIDTH / 2 * 2;
        input[right..right + 2].copy_from_slice(&0x07e0_u16.to_le_bytes());
        let bottom = HEIGHT / 2 * STRIDE;
        input[bottom..bottom + 2].copy_from_slice(&0x001f_u16.to_le_bytes());

        let device = tempfile::tempfile().unwrap();
        device.set_len(24).unwrap();
        let layout = Layout {
            width: 2,
            height: 2,
            pitch: 12,
            bytes_per_pixel: 4,
            size: 24,
            format: "XRGB8888",
        };
        let mut framebuffer = Framebuffer::map(device, layout).unwrap();
        framebuffer.bytes.copy_from_slice(&input);
        framebuffer.map.fill(0xff);
        framebuffer.submit();
        assert_eq!(
            &framebuffer.map[..12],
            &[0, 0, 255, 0, 0, 255, 0, 0, 255, 255, 255, 255]
        );
        assert_eq!(&framebuffer.map[12..16], &[255, 0, 0, 0]);

        let mut rgb565 = [0; 4];
        render(&input, &mut rgb565, 2, 1, 4, 2);
        assert_eq!(rgb565, [0, 0xf8, 0xe0, 7]);
    }
}
