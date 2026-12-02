//! Shared fixed-display damage geometry and blocking event waits.
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd},
    time::Duration,
};
pub const WIDTH: usize = 1024;
pub const HEIGHT: usize = 768;
pub const STRIDE: usize = WIDTH * 2;
pub const FRAME_BYTES: usize = STRIDE * HEIGHT;
/// A clipped, nonempty rectangle in physical display pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}
impl Rect {
    pub const FULL: Self = Self {
        x: 0,
        y: 0,
        width: WIDTH,
        height: HEIGHT,
    };
    /// Clip a wire-protocol rectangle, including negative origins and large sizes.
    #[must_use]
    pub fn clip(x: i32, y: i32, width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let x0 = i64::from(x).clamp(0, 1024);
        let y0 = i64::from(y).clamp(0, 768);
        let x1 = (i64::from(x) + i64::from(width)).clamp(0, 1024);
        let y1 = (i64::from(y) + i64::from(height)).clamp(0, 768);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some(Self {
            x: usize::try_from(x0).ok()?,
            y: usize::try_from(y0).ok()?,
            width: usize::try_from(x1 - x0).ok()?,
            height: usize::try_from(y1 - y0).ok()?,
        })
    }
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self {
            x,
            y,
            width: (self.x + self.width).max(other.x + other.width) - x,
            height: (self.y + self.height).max(other.y + other.height) - y,
        }
    }
    #[must_use]
    pub fn intersects(self, other: Self) -> bool {
        self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }
}
/// Sleep until a file descriptor becomes readable or the deadline expires.
///
/// # Errors
/// Returns an OS error if polling fails, except an interrupted wait.
#[expect(
    unsafe_code,
    reason = "poll borrows a correctly-sized writable array only for this syscall"
)]
pub fn wait_for_input(fds: &[BorrowedFd<'_>], timeout: Duration) -> io::Result<()> {
    let mut pollfds: Vec<_> = fds
        .iter()
        .map(|fd| libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    let count = pollfds
        .len()
        .try_into()
        .map_err(|_| io::Error::other("too many poll descriptors"))?;
    let millis = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: pollfds has count initialized writable elements; no descriptor is owned or closed here.
    if unsafe { libc::poll(pollfds.as_mut_ptr(), count, millis) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::Rect;
    #[test]
    fn wire_damage_is_clipped_without_integer_overflow() {
        assert_eq!(
            Rect::clip(-10, -10, 20, 20),
            Some(Rect {
                x: 0,
                y: 0,
                width: 10,
                height: 10
            })
        );
        assert_eq!(Rect::clip(0, 0, i32::MAX, i32::MAX), Some(Rect::FULL));
        assert_eq!(Rect::clip(i32::MAX, 0, i32::MAX, 1), None);
        assert_eq!(Rect::clip(0, 0, -1, 1), None);
        assert_eq!(Rect::clip(1024, 0, 1, 1), None);
    }
}
