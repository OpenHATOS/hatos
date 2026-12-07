//! Shared fixed-display damage geometry and blocking event waits.
pub mod accessibility;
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
    mod positive {
        use super::Rect;
        use crate::wait_for_input;
        use std::{
            io::Write,
            os::{fd::AsFd, unix::net::UnixStream},
            time::{Duration, Instant},
        };

        #[test]
        fn clip_inside_display_is_identity() {
            assert_eq!(
                Rect::clip(10, 20, 30, 40),
                Some(Rect {
                    x: 10,
                    y: 20,
                    width: 30,
                    height: 40
                })
            );
        }

        #[test]
        fn union_covers_both_inputs() {
            let a = Rect::clip(10, 20, 30, 40).unwrap();
            let b = Rect::clip(100, 200, 30, 40).unwrap();
            let union = a.union(b);
            for rect in [a, b] {
                assert!(union.x <= rect.x && union.y <= rect.y);
                assert!(union.x + union.width >= rect.x + rect.width);
                assert!(union.y + union.height >= rect.y + rect.height);
            }
            assert_eq!(a.union(a), a);
        }

        #[test]
        fn wait_returns_promptly_when_readable() {
            let (reader, mut writer) = UnixStream::pair().unwrap();
            writer.write_all(&[1]).unwrap();
            let start = Instant::now();
            assert!(wait_for_input(&[reader.as_fd()], Duration::from_secs(1)).is_ok());
            assert!(start.elapsed() < Duration::from_millis(500));
        }
    }

    mod negative {
        use super::Rect;
        use crate::wait_for_input;
        use std::{
            os::{fd::AsFd, unix::net::UnixStream},
            time::{Duration, Instant},
        };

        #[test]
        fn clip_rejects_empty_and_offscreen() {
            for (x, y, width, height) in [
                (0, 0, 0, 1),
                (0, 0, -1, 1),
                (0, 0, 1, 0),
                (0, 0, 1, -1),
                (1024, 0, 1, 1),
                (0, 768, 1, 1),
                (-10, 0, 10, 1),
                (0, -10, 1, 10),
            ] {
                assert_eq!(Rect::clip(x, y, width, height), None);
            }
        }

        #[test]
        fn wait_times_out_when_nothing_is_readable() {
            let (reader, _writer) = UnixStream::pair().unwrap();
            let start = Instant::now();
            assert!(wait_for_input(&[reader.as_fd()], Duration::from_millis(30)).is_ok());
            assert!(start.elapsed() >= Duration::from_millis(25));
        }
    }

    mod robustness {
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
        use super::Rect;
        use crate::wait_for_input;
        use proptest::prelude::*;
        use std::{
            io::Write,
            os::{fd::AsFd, unix::net::UnixStream},
            time::{Duration, Instant},
        };

        proptest! {
            #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]

            #[test]
            fn clip_is_always_inside_the_display(
                x in prop_oneof![any::<i32>(), -32i32..1057],
                y in prop_oneof![any::<i32>(), -32i32..801],
                width in prop_oneof![any::<i32>(), -32i32..1057],
                height in prop_oneof![any::<i32>(), -32i32..801],
            ) {
                if let Some(r) = Rect::clip(x, y, width, height) {
                    prop_assert!(i64::try_from(r.x).unwrap() >= 0 && i64::try_from(r.y).unwrap() >= 0);
                    prop_assert!(r.width > 0 && r.height > 0);
                    prop_assert!(r.x + r.width <= 1024 && r.y + r.height <= 768);
                }
            }

            #[test]
            fn union_is_commutative_and_intersects_is_symmetric(
                x1 in -1024i32..1024, y1 in -768i32..768, w1 in 1i32..2049, h1 in 1i32..1537,
                x2 in -1024i32..1024, y2 in -768i32..768, w2 in 1i32..2049, h2 in 1i32..1537,
            ) {
                if let (Some(a), Some(b)) = (Rect::clip(x1, y1, w1, h1), Rect::clip(x2, y2, w2, h2)) {
                    prop_assert_eq!(a.union(b), b.union(a));
                    prop_assert_eq!(a.intersects(b), b.intersects(a));
                }
            }
        }

        #[test]
        fn wait_returns_promptly_when_the_peer_has_hung_up() {
            let (reader, peer) = UnixStream::pair().unwrap();
            drop(peer);
            let start = Instant::now();
            assert!(wait_for_input(&[reader.as_fd()], Duration::from_secs(2)).is_ok());
            assert!(start.elapsed() < Duration::from_millis(500));
        }

        #[test]
        fn wait_with_no_descriptors_and_huge_timeout() {
            assert!(wait_for_input(&[], Duration::from_millis(1)).is_ok());
            let (reader, mut writer) = UnixStream::pair().unwrap();
            writer.write_all(&[1]).unwrap();
            let start = Instant::now();
            assert!(wait_for_input(&[reader.as_fd()], Duration::MAX).is_ok());
            assert!(start.elapsed() < Duration::from_millis(500));
        }
    }
}
