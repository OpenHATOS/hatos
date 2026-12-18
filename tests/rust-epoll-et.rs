//! AArch64 guest fixture verifying edge-triggered `epoll` wakeups: an eventfd
//! write wakes a watcher even when the counter stays readable, including the
//! SIGCHLD wakeup used by an async child waiter for successive children.

use std::{
    ffi::{c_int, c_long},
    io,
    sync::atomic::{AtomicI32, Ordering},
};

const SYS_EVENTFD2: c_long = 19;
const SYS_EPOLL_CREATE1: c_long = 20;
const SYS_EPOLL_CTL: c_long = 21;
const SYS_EPOLL_PWAIT: c_long = 22;
const SYS_WRITE: c_long = 64;

const EPOLL_CTL_ADD: c_long = 1;
const EPOLLIN: u32 = 0x1;
const EPOLLET: u32 = 1 << 31;
const EFD_NONBLOCK: c_long = 0o4000;
const EFD_CLOEXEC: c_long = 0o200_0000;

const SIGCHLD: c_int = 17;
const EINTR: i32 = 4;

#[repr(C)]
#[derive(Clone, Copy)]
struct EpollEvent {
    events: u32,
    pad: u32,
    data: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Sigaction {
    sa_handler: usize,
    sa_mask: [u64; 16],
    sa_flags: c_int,
    sa_restorer: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

unsafe extern "C" {
    fn syscall(n: c_long, ...) -> c_long;
    fn fork() -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn sigaction(sig: c_int, act: *const Sigaction, oldact: *mut Sigaction) -> c_int;
    fn nanosleep(req: *const Timespec, rem: *mut Timespec) -> c_int;
    fn _exit(status: c_int) -> !;
}

static WAKE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn sigchld_handler(_sig: c_int) {
    let fd = WAKE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let one: u64 = 1;
        // SAFETY: Writes eight eventfd counter bytes from a valid stack slot.
        let _ = unsafe { syscall(SYS_WRITE, c_long::from(fd), &raw const one, 8usize) };
    }
}

fn fail(message: &str) -> ! {
    println!("EPOLL ET TEST FAIL: {message}");
    // SAFETY: Terminates the fixture with a failure status.
    unsafe { _exit(1) }
}

fn wait_for_wake(epfd: c_long, timeout_ms: c_long) -> (c_long, EpollEvent) {
    let mut event = [EpollEvent {
        events: 0,
        pad: 0,
        data: 0,
    }];
    loop {
        // SAFETY: Passes a valid one-element event buffer; sigmask and sigsetsize are zero.
        let ret = unsafe {
            syscall(
                SYS_EPOLL_PWAIT,
                epfd,
                event.as_mut_ptr(),
                1usize,
                timeout_ms,
                0usize,
                0usize,
            )
        };
        if ret == -1 {
            let err = io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == EINTR {
                continue;
            }
            fail(&format!("epoll_pwait failed with errno {err}"));
        }
        return (ret, event[0]);
    }
}

fn fork_exiting_child(code: i32) -> c_int {
    // SAFETY: `fork` has no userspace preconditions.
    let pid = unsafe { fork() };
    if pid < 0 {
        fail("fork failed");
    }
    if pid == 0 {
        let delay = Timespec {
            tv_sec: 0,
            tv_nsec: 40_000_000,
        };
        // SAFETY: Sleeps briefly, then exits with `code`; the parent reaps the child.
        unsafe {
            let _ = nanosleep(&raw const delay, core::ptr::null_mut());
            _exit(code);
        }
    }
    pid
}

fn reap_child(pid: c_int, expected_code: i32) {
    let mut status: c_int = 0;
    // SAFETY: `status` and `pid` come from `fork_exiting_child`.
    let waited = unsafe { waitpid(pid, &raw mut status, 0) };
    if waited != pid || status != expected_code << 8 {
        fail(&format!(
            "waitpid returned {waited} with status {status:#x}, expected exit {expected_code}"
        ));
    }
}

fn main() {
    println!("EPOLL ET TEST BEGIN");
    // SAFETY: Allocates an eventfd with valid flags.
    let efd = unsafe { syscall(SYS_EVENTFD2, 0usize, EFD_NONBLOCK | EFD_CLOEXEC) };
    let event_fd = i32::try_from(efd).unwrap_or(-1);
    if event_fd < 0 {
        fail("eventfd2 failed");
    }
    WAKE_FD.store(event_fd, Ordering::Relaxed);

    let action = Sigaction {
        sa_handler: sigchld_handler as *const () as usize,
        sa_mask: [0; 16],
        sa_flags: 0,
        sa_restorer: 0,
    };
    // SAFETY: Installs a valid SIGCHLD handler before any child is created.
    if unsafe { sigaction(SIGCHLD, &raw const action, core::ptr::null_mut()) } != 0 {
        fail("sigaction(SIGCHLD) failed");
    }

    // SAFETY: `epoll_create1` only takes flags.
    let epfd = unsafe { syscall(SYS_EPOLL_CREATE1, 0usize) };
    if epfd < 0 {
        fail("epoll_create1 failed");
    }
    let marker = 0x4554_1234_ABCD_u64;
    let register = EpollEvent {
        events: EPOLLIN | EPOLLET,
        pad: 0,
        data: marker,
    };
    // SAFETY: Registers the eventfd with a valid epoll event structure.
    if unsafe {
        syscall(
            SYS_EPOLL_CTL,
            epfd,
            EPOLL_CTL_ADD,
            c_long::from(event_fd),
            &raw const register,
        )
    } != 0
    {
        fail("epoll_ctl ADD failed");
    }

    // Each child exits after the parent starts waiting in epoll_pwait. The
    // SIGCHLD handler writes the eventfd but never reads it, so the counter
    // remains readable across both children, like a Tokio waker eventfd.
    for (round, code) in [(0, 42), (1, 7)] {
        let child = fork_exiting_child(code);
        let (ready, event) = wait_for_wake(epfd, 2000);
        if ready != 1 {
            fail(&format!(
                "round {round}: eventfd stayed readable but epoll_pwait returned {ready} instead of an edge"
            ));
        }
        if event.events & EPOLLIN == 0 || event.data != marker {
            fail(&format!(
                "round {round}: unexpected event flags {:#x} data {:#x}",
                event.events, event.data
            ));
        }
        reap_child(child, code);
    }

    println!("EPOLL ET TEST PASS");
}
