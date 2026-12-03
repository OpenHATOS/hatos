use hatos_graphics::FRAME_BYTES;
use std::fs::File;
use std::{fs::OpenOptions, io};

/// Fixed-size, coherent framebuffer mapping for the built-in QEMU display.
pub struct Framebuffer {
    _device: File,
    pub bytes: memmap2::MmapMut,
}
impl Framebuffer {
    #[expect(
        unsafe_code,
        reason = "The fixed QEMU simplefb device is stable for the compositor lifetime"
    )]
    pub fn open() -> io::Result<Self> {
        let device = OpenOptions::new().read(true).write(true).open("/dev/fb0")?;
        // SAFETY: This target's built-in simplefb memory is a fixed FRAME_BYTES region,
        // cannot be truncated or hot-unplugged, and the device handle is retained.
        let bytes = unsafe {
            memmap2::MmapOptions::new()
                .len(FRAME_BYTES)
                .map_mut(&device)?
        };
        Ok(Self {
            _device: device,
            bytes,
        })
    }
}
