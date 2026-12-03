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
    process::{Child, Command, Stdio},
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

struct Session {
    master: File,
    child: Child,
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

    fn read_screen(&mut self, app: &App) -> io::Result<bool> {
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
            let view = screen_view(self.screen.screen());
            let rows: Vec<slint::SharedString> = view.rows.into_iter().map(Into::into).collect();
            app.set_terminal_rows(Rc::new(slint::VecModel::from(rows)).into());
            app.set_cursor_row(i32::from(view.cursor_row));
            app.set_cursor_column(i32::from(view.cursor_column));
            app.set_cursor_visible(view.cursor_visible);
        }
        if !closed && !self.input.is_empty() {
            self.flush_input()?;
        }
        Ok(closed)
    }
}

impl Drop for Session {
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
        let message = match session.read_screen(&app) {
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
