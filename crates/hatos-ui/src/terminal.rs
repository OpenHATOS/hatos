//! Persistent local Brush session and VT screen for the graphical Console.
use crate::App;
use nix::{fcntl, libc, pty};
use slint::ComponentHandle;
use std::{
    cell::RefCell,
    fs::File,
    io::{self, Read, Write},
    num::NonZeroU16,
    os::{fd::AsFd, unix::process::CommandExt},
    process::{Child, Command, ExitStatus, Stdio},
    rc::Rc,
    time::Duration,
};

const ROWS: NonZeroU16 = NonZeroU16::new(36).unwrap();
const COLS: NonZeroU16 = NonZeroU16::new(96).unwrap();
const BUFFER_SIZE: usize = 4096;

thread_local! {
    static CONSOLE: RefCell<Option<Console>> = const { RefCell::new(None) };
}

struct Console {
    window: slint::Weak<App>,
    session: Option<Session>,
}

trait ShellProcess {
    fn kill(&mut self) -> io::Result<()>;
    fn wait(&mut self) -> io::Result<ExitStatus>;
}

impl ShellProcess for Child {
    fn kill(&mut self) -> io::Result<()> {
        Child::kill(self)
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        Child::wait(self)
    }
}

struct Session<M: Read + Write = File, C: ShellProcess = Child> {
    master: M,
    child: C,
    screen: vt100::Parser,
    input: Vec<u8>,
}

impl Session {
    #[expect(
        unsafe_code,
        reason = "Acquire the controlling terminal in the forked child"
    )]
    fn start() -> io::Result<Self> {
        let size = pty::Winsize {
            ws_row: ROWS.get(),
            ws_col: COLS.get(),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = pty::openpty(Some(&size), None)?;
        for fd in [&pty.master, &pty.slave] {
            fcntl::fcntl(fd, fcntl::FcntlArg::F_SETFD(fcntl::FdFlag::FD_CLOEXEC))?;
        }
        fcntl::fcntl(
            &pty.master,
            fcntl::FcntlArg::F_SETFL(fcntl::OFlag::O_NONBLOCK),
        )?;
        let slave = File::from(pty.slave);
        let mut command = Command::new("/bin/brush");
        command
            .args(["--noprofile", "--norc", "--no-config", "--input-backend=vt"])
            .env("TERM", "vt100")
            .env("PATH", "/bin")
            .env("HOME", "/")
            .env("USER", "hatos")
            .env("SHELL", "/bin/brush")
            .env("PS1", "hatos> ")
            .env("HISTFILE", "")
            .current_dir("/")
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        // SAFETY: The closure runs only async-signal-safe syscalls after fork.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(Self {
            master: File::from(pty.master),
            child: command.spawn()?,
            screen: vt100::Parser::new(ROWS, COLS, 0),
            input: Vec::new(),
        })
    }
}

impl<M: Read + Write, C: ShellProcess> Session<M, C> {
    fn flush_input(&mut self) -> io::Result<()> {
        match self.master.write(&self.input) {
            Ok(count) => {
                self.input.drain(..count);
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn pump(&mut self, mut publish: impl FnMut(&ScreenView)) -> io::Result<bool> {
        let mut buffer = [0; BUFFER_SIZE];
        let mut changed = false;
        let mut closed = false;
        for _ in 0..4 {
            match self.master.read(&mut buffer) {
                Ok(0) => {
                    closed = true;
                    break;
                }
                Ok(count) => {
                    self.screen.process(&buffer[..count]);
                    changed = true;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.raw_os_error() == Some(libc::EIO) => {
                    closed = true;
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        if changed {
            publish(&screen_view(self.screen.screen()));
        }
        if !closed && !self.input.is_empty() {
            self.flush_input()?;
        }
        Ok(closed)
    }
}

impl<M: Read + Write, C: ShellProcess> Drop for Session<M, C> {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Console {
    fn start(&mut self, app: &App) {
        app.set_cursor_visible(false);
        match Session::start() {
            Ok(session) => {
                self.session = Some(session);
                app.set_terminal_rows(slint::ModelRc::default());
                app.set_terminal_status("".into());
            }
            Err(error) => app.set_terminal_status(
                format!("Could not start Brush: {error}. Press Enter to retry.").into(),
            ),
        }
    }

    fn key(&mut self, code: u16, shift: bool, control: bool) {
        let Some(session) = &mut self.session else {
            if code == 28
                && let Some(app) = self.window.upgrade()
            {
                self.start(&app);
            }
            return;
        };
        if let Some(bytes) = key_bytes(
            code,
            shift,
            control,
            session.screen.screen().application_cursor(),
        ) {
            queue_input(session, &bytes);
        }
    }
}

fn key_bytes(code: u16, shift: bool, control: bool, application_cursor: bool) -> Option<Vec<u8>> {
    let text = match code {
        1 => "\x1b",
        14 => "\x7f",
        15 => "\t",
        28 => "\r",
        102 => "\x1b[H",
        107 => "\x1b[F",
        111 => "\x1b[3~",
        103 | 108 | 106 | 105 => {
            let keys = if application_cursor {
                ["\x1bOA", "\x1bOB", "\x1bOC", "\x1bOD"]
            } else {
                ["\x1b[A", "\x1b[B", "\x1b[C", "\x1b[D"]
            };
            keys[match code {
                103 => 0,
                108 => 1,
                106 => 2,
                _ => 3,
            }]
        }
        _ => {
            let text = crate::display::key_text(code, shift)?;
            return if control {
                match text.bytes().next().map(|byte| byte.to_ascii_lowercase()) {
                    Some(byte @ b'a'..=b'z') => Some(vec![byte - b'a' + 1]),
                    _ => None,
                }
            } else {
                Some(text.as_bytes().to_vec())
            };
        }
    };
    Some(text.as_bytes().to_vec())
}

fn queue(input: &mut Vec<u8>, bytes: &[u8]) -> bool {
    if input.len() + bytes.len() > BUFFER_SIZE {
        return false;
    }
    input.extend_from_slice(bytes);
    true
}

fn queue_input(session: &mut Session, bytes: &[u8]) {
    if queue(&mut session.input, bytes) {
        // I/O errors are reported by the next update of the session.
        let _ = session.flush_input();
    }
}

fn poll_timeout(pending_input: bool, timeout: Duration) -> Duration {
    if pending_input {
        timeout.min(Duration::from_millis(16))
    } else {
        timeout
    }
}

struct ScreenView {
    rows: Vec<String>,
    cursor_row: u16,
    cursor_column: u16,
    cursor_visible: bool,
}

fn screen_view(screen: &vt100::Screen) -> ScreenView {
    let (cursor_row, cursor_column) = screen.cursor_position();
    ScreenView {
        rows: screen.rows(0, COLS.get()).collect(),
        cursor_row,
        cursor_column,
        cursor_visible: !screen.hide_cursor() && cursor_column < COLS.get(),
    }
}

fn read_screen(session: &mut Session, app: &App) -> io::Result<bool> {
    session.pump(|view| {
        let rows: Vec<slint::SharedString> =
            view.rows.iter().map(|row| row.as_str().into()).collect();
        app.set_terminal_rows(Rc::new(slint::VecModel::from(rows)).into());
        app.set_cursor_row(i32::from(view.cursor_row));
        app.set_cursor_column(i32::from(view.cursor_column));
        app.set_cursor_visible(view.cursor_visible);
    })
}

pub fn install(app: &App) {
    CONSOLE.with_borrow_mut(|slot| {
        let mut console = Console {
            window: app.as_weak(),
            session: None,
        };
        console.start(app);
        *slot = Some(console);
    });
}

pub fn key(code: u16, shift: bool, control: bool, down: bool) -> bool {
    CONSOLE.with_borrow_mut(|slot| {
        if let Some(console) = slot {
            if down {
                console.key(code, shift, control);
            }
            return true;
        }
        false
    })
}

pub fn update() {
    CONSOLE.with_borrow_mut(|slot| {
        let Some(console) = slot else { return };
        let (Some(app), Some(session)) = (console.window.upgrade(), &mut console.session) else {
            return;
        };
        let message = match read_screen(session, &app) {
            Ok(false) => return,
            Ok(true) => "Session ended. Press Enter to start a new shell.".to_owned(),
            Err(error) => format!("Terminal I/O: {error}. Press Enter to start a new shell."),
        };
        console.session = None;
        app.set_cursor_visible(false);
        app.set_terminal_status(message.into());
    });
}

pub fn wait_for_input(wayland: std::os::fd::BorrowedFd<'_>, timeout: Duration) -> io::Result<()> {
    CONSOLE.with_borrow(|slot| {
        if let Some(session) = slot.as_ref().and_then(|console| console.session.as_ref()) {
            let timeout = poll_timeout(!session.input.is_empty(), timeout);
            hatos_graphics::wait_for_input(&[wayland, session.master.as_fd()], timeout)
        } else {
            hatos_graphics::wait_for_input(&[wayland], timeout)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::{cell::Cell, collections::VecDeque, os::unix::process::ExitStatusExt, time::Instant};

    struct ScriptedMaster {
        reads: VecDeque<io::Result<Vec<u8>>>,
        writes: VecDeque<io::Result<usize>>,
        written: Vec<u8>,
        attempts: usize,
        published: Rc<Cell<bool>>,
        published_before_write: bool,
    }

    impl Read for ScriptedMaster {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let bytes = self.reads.pop_front().expect("unexpected read")?;
            buffer[..bytes.len()].copy_from_slice(&bytes);
            Ok(bytes.len())
        }
    }

    impl Write for ScriptedMaster {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.attempts += 1;
            self.published_before_write = self.published.get();
            let count = self.writes.pop_front().expect("unexpected write")?;
            self.written.extend_from_slice(&bytes[..count]);
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct RecordingChild(Rc<RefCell<Vec<&'static str>>>);
    impl ShellProcess for RecordingChild {
        fn kill(&mut self) -> io::Result<()> {
            self.0.borrow_mut().push("kill");
            Ok(())
        }
        fn wait(&mut self) -> io::Result<ExitStatus> {
            self.0.borrow_mut().push("wait");
            Ok(ExitStatus::from_raw(0))
        }
    }

    fn session(
        reads: Vec<io::Result<Vec<u8>>>,
        writes: Vec<io::Result<usize>>,
        input: &[u8],
    ) -> Session<ScriptedMaster, RecordingChild> {
        Session {
            master: ScriptedMaster {
                reads: reads.into(),
                writes: writes.into(),
                written: Vec::new(),
                attempts: 0,
                published: Rc::new(Cell::new(false)),
                published_before_write: false,
            },
            child: RecordingChild(Rc::default()),
            screen: vt100::Parser::new(ROWS, COLS, 0),
            input: input.to_vec(),
        }
    }

    fn blocked() -> io::Error {
        io::Error::from(io::ErrorKind::WouldBlock)
    }

    mod positive {
        use super::*;

        #[test]
        fn output_updates_the_view_and_flushes_pending_input() {
            let mut session = session(
                vec![Ok(b"ready".to_vec()), Err(blocked())],
                vec![Ok(4)],
                b"abc\r",
            );
            let published = session.master.published.clone();
            let mut rows = Vec::new();
            let closed = session
                .pump(|view| {
                    rows = view.rows.clone();
                    published.set(true);
                })
                .unwrap();
            assert_eq!(rows[0], "ready");
            assert!(!closed);
            assert!(session.master.published_before_write);
            assert_eq!(session.master.written, b"abc\r");
            assert_eq!(session.input, [] as [u8; 0]);
        }

        #[test]
        fn eof_closes_the_session() {
            let mut session = session(vec![Ok(Vec::new())], vec![], b"pending");
            assert!(session.pump(|_| panic!("unexpected view")).unwrap());
            assert_eq!(session.master.attempts, 0);
            assert_eq!(session.input, b"pending");
        }

        #[test]
        fn special_keys_send_vt100_sequences() {
            for (code, expected) in [
                (1, &b"\x1b"[..]),
                (14, b"\x7f"),
                (15, b"\t"),
                (28, b"\r"),
                (102, b"\x1b[H"),
                (107, b"\x1b[F"),
                (111, b"\x1b[3~"),
                (103, b"\x1b[A"),
                (108, b"\x1b[B"),
                (106, b"\x1b[C"),
                (105, b"\x1b[D"),
            ] {
                assert_eq!(
                    key_bytes(code, false, false, false).as_deref(),
                    Some(expected),
                    "key {code}"
                );
            }
        }

        #[test]
        fn application_cursor_mode_changes_arrow_sequences() {
            for (code, expected) in [
                (103, &b"\x1bOA"[..]),
                (108, b"\x1bOB"),
                (106, b"\x1bOC"),
                (105, b"\x1bOD"),
            ] {
                assert_eq!(
                    key_bytes(code, false, false, true).as_deref(),
                    Some(expected),
                    "key {code}"
                );
            }
        }

        #[test]
        fn control_letters_map_to_c0_codes() {
            assert_eq!(key_bytes(46, false, true, false), Some(vec![0x03]));
            assert_eq!(key_bytes(30, true, true, false), Some(vec![0x01]));
        }

        #[test]
        fn printable_keys_follow_shift() {
            assert_eq!(key_bytes(30, false, false, false), Some(b"a".to_vec()));
            assert_eq!(key_bytes(30, true, false, false), Some(b"A".to_vec()));
        }

        #[test]
        fn screen_view_tracks_text_and_cursor() {
            let mut parser = vt100::Parser::new(ROWS, COLS, 0);
            parser.process(b"hello\r\n");
            let view = screen_view(parser.screen());
            assert_eq!(view.rows[0], "hello");
            assert_eq!((view.cursor_row, view.cursor_column), (1, 0));
            assert!(view.cursor_visible);
            parser.process(b"\x1b[?25l");
            assert!(!screen_view(parser.screen()).cursor_visible);
        }
    }

    mod negative {
        use super::*;

        #[test]
        fn a_read_error_is_returned() {
            let mut session = session(vec![Err(io::Error::other("bad"))], vec![], b"");
            let error = session.pump(|_| panic!("unexpected view")).unwrap_err();
            assert_eq!(error.to_string(), "bad");
        }

        #[test]
        fn unmapped_or_non_letter_control_keys_send_nothing() {
            assert_eq!(key_bytes(0, false, false, false), None);
            assert_eq!(key_bytes(255, false, false, false), None);
            assert_eq!(key_bytes(2, false, true, false), None);
        }

        #[test]
        fn input_over_4096_bytes_is_refused_whole() {
            let pattern: Vec<u8> = (b'a'..=b'z').cycle().take(4096).collect();
            let mut input = pattern.clone();
            assert!(!queue(&mut input, b"x"));
            assert_eq!(input, pattern);
            let mut input = pattern[..4095].to_vec();
            assert!(queue(&mut input, b"x"));
            assert_eq!(input.len(), 4096);
            assert_eq!(input.last(), Some(&b'x'));
        }
    }

    mod robustness {
        use super::*;

        #[test]
        fn eio_closes_the_session() {
            let mut session = session(
                vec![Err(io::Error::from_raw_os_error(libc::EIO))],
                vec![],
                b"",
            );
            assert!(session.pump(|_| panic!("unexpected view")).unwrap());
        }

        #[test]
        fn a_short_write_keeps_the_unwritten_suffix() {
            let mut session = session(vec![Err(blocked())], vec![Ok(3)], b"0123456789");
            assert!(!session.pump(|_| panic!("unexpected view")).unwrap());
            assert_eq!(session.input, b"3456789");
            assert_eq!(session.master.written, b"012");
        }

        #[test]
        fn a_blocked_write_keeps_all_input() {
            let mut session = session(vec![Err(blocked())], vec![Err(blocked())], b"0123456789");
            assert!(!session.pump(|_| panic!("unexpected view")).unwrap());
            assert_eq!(session.input, b"0123456789");
            assert_eq!(session.master.written, [] as [u8; 0]);
        }

        #[test]
        fn a_write_error_still_delivers_the_screen() {
            let mut session = session(
                vec![Ok(b"x".to_vec()), Err(blocked())],
                vec![Err(io::Error::from_raw_os_error(libc::EIO))],
                b"pending",
            );
            let published = session.master.published.clone();
            let mut rows = Vec::new();
            let error = session
                .pump(|view| {
                    rows = view.rows.clone();
                    published.set(true);
                })
                .unwrap_err();
            assert_eq!(rows[0], "x");
            assert!(session.master.published_before_write);
            assert_eq!(error.raw_os_error(), Some(libc::EIO));
            assert_eq!(session.input, b"pending");
        }

        #[test]
        fn dropping_a_session_kills_and_reaps_only_its_direct_child() {
            let session = session(vec![], vec![], b"");
            let calls = session.child.0.clone();
            // Drop does not signal descendants; survival depends on job group and SIGHUP disposition.
            drop(session);
            assert_eq!(*calls.borrow(), ["kill", "wait"]);
        }

        struct OwnedChild {
            child: Child,
            deadline: Instant,
            reaped: Rc<Cell<bool>>,
        }
        impl ShellProcess for OwnedChild {
            fn kill(&mut self) -> io::Result<()> {
                self.child.kill()
            }
            fn wait(&mut self) -> io::Result<ExitStatus> {
                loop {
                    if let Some(status) = self.child.try_wait()? {
                        self.reaped.set(true);
                        return Ok(status);
                    }
                    if Instant::now() >= self.deadline {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "child deadline"));
                    }
                    std::thread::yield_now();
                }
            }
        }
        impl Drop for OwnedChild {
            fn drop(&mut self) {
                if !self.reaped.get() {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                }
            }
        }

        #[test]
        fn dropping_a_session_reaps_a_real_child() {
            let child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
            let pid = child.id();
            let deadline = Instant::now() + Duration::from_secs(5);
            let reaped = Rc::new(Cell::new(false));
            let session = Session {
                master: ScriptedMaster {
                    reads: VecDeque::new(),
                    writes: VecDeque::new(),
                    written: Vec::new(),
                    attempts: 0,
                    published: Rc::new(Cell::new(false)),
                    published_before_write: false,
                },
                child: OwnedChild {
                    child,
                    deadline,
                    reaped: reaped.clone(),
                },
                screen: vt100::Parser::new(ROWS, COLS, 0),
                input: Vec::new(),
            };
            drop(session);
            assert!(reaped.get(), "child was not reaped before the deadline");
            assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
        }

        #[test]
        fn poll_timeout_is_capped_while_input_is_pending() {
            assert_eq!(
                poll_timeout(false, Duration::from_secs(1)),
                Duration::from_secs(1)
            );
            assert_eq!(
                poll_timeout(true, Duration::from_secs(1)),
                Duration::from_millis(16)
            );
            assert_eq!(
                poll_timeout(true, Duration::from_millis(5)),
                Duration::from_millis(5)
            );
        }

        #[test]
        fn a_full_width_line_hides_the_cursor() {
            let mut parser = vt100::Parser::new(ROWS, COLS, 0);
            parser.process(&[b'x'; 96]);
            let view = screen_view(parser.screen());
            assert_eq!(view.cursor_row, 0);
            assert_eq!(view.cursor_column, 96);
            assert!(!view.cursor_visible);
        }
    }
}
