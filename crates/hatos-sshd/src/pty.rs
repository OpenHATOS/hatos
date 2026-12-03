//! Linux PTY boundary and Tokio readiness adapter.
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf, unix::AsyncFd};
#[derive(Clone)]
pub struct Master(pub Arc<AsyncFd<File>>);
#[derive(Clone, Copy)]
pub struct Size {
    pub columns: u16,
    pub rows: u16,
}
impl Default for Size {
    fn default() -> Self {
        Self {
            columns: 80,
            rows: 24,
        }
    }
}
impl Size {
    pub fn new(columns: u32, rows: u32) -> Self {
        Self {
            columns: u16::try_from((if columns == 0 { 80 } else { columns }).clamp(1, 4096))
                .unwrap_or(80),
            rows: u16::try_from((if rows == 0 { 24 } else { rows }).clamp(1, 4096)).unwrap_or(24),
        }
    }
}
#[expect(
    unsafe_code,
    reason = "openpty returns owned descriptors; ioctl and fcntl configure those descriptors"
)]
pub fn open(size: Size) -> io::Result<(Master, File)> {
    let mut master = -1;
    let mut slave = -1;
    let winsize = libc::winsize {
        ws_row: size.rows,
        ws_col: size.columns,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: All output pointers and winsize are valid; optional termios and name are null.
    if unsafe {
        libc::openpty(
            &raw mut master,
            &raw mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &raw const winsize,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Successful openpty returned two distinct newly owned descriptors.
    let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
    for file in [&master, &slave] {
        // SAFETY: Each descriptor is owned here; CLOEXEC prevents leaking it into unrelated children.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    // SAFETY: fcntl operates on the owned master; O_NONBLOCK is required by AsyncFd.
    if unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: AsyncFd owns the File, whose descriptor cannot change or close before it drops.
    let master = unsafe { AsyncFd::register(master)? };
    Ok((Master(Arc::new(master)), slave))
}
#[expect(
    unsafe_code,
    reason = "The child must become a session leader and acquire its PTY before exec"
)]
pub fn new_session(command: &mut tokio::process::Command, terminal: bool) {
    // SAFETY: The post-fork closure only invokes async-signal-safe Linux syscalls.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 || (terminal && libc::ioctl(0, libc::TIOCSCTTY, 0) < 0) {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}
#[expect(
    unsafe_code,
    reason = "TIOCSWINSZ borrows the initialized winsize only during the syscall"
)]
pub fn resize(master: &Master, size: Size) -> io::Result<()> {
    let winsize = libc::winsize {
        ws_row: size.rows,
        ws_col: size.columns,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: The live PTY descriptor and initialized winsize remain valid throughout ioctl.
    if unsafe { libc::ioctl(master.0.get_ref().as_raw_fd(), libc::TIOCSWINSZ, &winsize) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
impl AsyncRead for Master {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            let mut ready = std::task::ready!(self.0.poll_read_ready(cx))?;
            match ready.try_io(|inner| {
                let mut file = inner.get_ref();
                file.read(buffer.initialize_unfilled())
            }) {
                Ok(Ok(count)) => {
                    buffer.advance(count);
                    return Poll::Ready(Ok(()));
                }
                Ok(Err(error)) if error.raw_os_error() == Some(libc::EIO) => {
                    return Poll::Ready(Ok(()));
                }
                Ok(Err(error)) => return Poll::Ready(Err(error)),
                Err(_) => {}
            }
        }
    }
}
impl AsyncWrite for Master {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        loop {
            let mut ready = std::task::ready!(self.0.poll_write_ready(cx))?;
            if let Ok(result) = ready.try_io(|inner| {
                let mut file = inner.get_ref();
                file.write(bytes)
            }) {
                return Poll::Ready(result);
            }
        }
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[expect(
        unsafe_code,
        reason = "test-only TIOCGWINSZ read; libc is already a dependency"
    )]
    fn slave_size(slave: &File) -> (u16, u16) {
        let mut size = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: The slave is a valid open descriptor and size is a correctly sized output pointer.
        let result = unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCGWINSZ, &raw mut size) };
        assert_eq!(result, 0, "TIOCGWINSZ: {}", io::Error::last_os_error());
        (size.ws_col, size.ws_row)
    }

    mod positive {
        use super::*;
        #[tokio::test]
        async fn open_applies_the_requested_size() {
            let (_master, slave) = open(Size::new(100, 40)).unwrap();
            assert_eq!(slave_size(&slave), (100, 40));
        }
        #[tokio::test]
        async fn resize_changes_it() {
            let (master, slave) = open(Size::new(100, 40)).unwrap();
            resize(&master, Size::new(120, 50)).unwrap();
            assert_eq!(slave_size(&slave), (120, 50));
        }
        use tokio::io::AsyncReadExt;
        #[tokio::test]
        async fn master_reads_eof_when_the_slave_closes() {
            let (mut master, slave) = open(Size::new(100, 40)).unwrap();
            drop(slave);
            let mut buffer = [0; 8];
            let count =
                tokio::time::timeout(std::time::Duration::from_secs(1), master.read(&mut buffer))
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(count, 0);
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn size_zero_and_oversize_clamp() {
            let zero = Size::new(0, 0);
            assert_eq!((zero.columns, zero.rows), (80, 24));
            let one = Size::new(1, 1);
            assert_eq!((one.columns, one.rows), (1, 1));
            let above = Size::new(4097, 4097);
            assert_eq!((above.columns, above.rows), (4096, 4096));
            let max = Size::new(u32::MAX, u32::MAX);
            assert_eq!((max.columns, max.rows), (4096, 4096));
        }
    }
    mod robustness {
        use super::*;
        use proptest::prelude::*;
        proptest! {
            #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
            #[test]
            fn size_new_never_panics_and_stays_in_range(columns in prop_oneof![any::<u32>(), 0u32..=2, 4095u32..=4097], rows in prop_oneof![any::<u32>(), 0u32..=2, 4095u32..=4097]) {
                let size = Size::new(columns, rows);
                prop_assert!((1..=4096).contains(&size.columns));
                prop_assert!((1..=4096).contains(&size.rows));
            }
        }
    }
}
