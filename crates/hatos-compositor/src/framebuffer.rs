#[cfg(target_arch = "x86_64")]
mod x86;
#[cfg(target_arch = "x86_64")]
pub use x86::Framebuffer;

#[cfg(not(target_arch = "x86_64"))]
mod fixed {
    use hatos_graphics::FRAME_BYTES;
    use std::fs::File;
    use std::{fs::OpenOptions, io, path::Path};

    /// Fixed-size, coherent framebuffer mapping for the built-in QEMU display.
    pub struct Framebuffer {
        _device: File,
        pub bytes: memmap2::MmapMut,
    }
    impl Framebuffer {
        /// Open the fixed RGB565 framebuffer.
        ///
        /// # Errors
        /// Returns the device open or mapping error.
        #[expect(
            unsafe_code,
            reason = "The fixed QEMU simplefb device is stable for the compositor lifetime"
        )]
        pub fn open(path: &Path) -> io::Result<Self> {
            let device = OpenOptions::new().read(true).write(true).open(path)?;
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
}
#[cfg(not(target_arch = "x86_64"))]
pub use fixed::Framebuffer;
