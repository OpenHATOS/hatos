//! Contract K8 for the x86-64 kernel: one gap-list line for each refused request, written
//! to the serial console when the kernel command line sets `hatos.syscall-log=1`.
//!
//! The rules and the line grammar live in `kernel_core::gap_log`. This module holds the
//! boot flag and the per-process table, and supplies events from the dispatcher and from
//! the fork, exec and exit paths in `user.rs`. With the option absent every hook returns
//! at once, so behaviour is unchanged.
#![expect(
    unsafe_code,
    reason = "the process table is a static that only the single-CPU syscall dispatcher touches"
)]

use alloc::{format, string::String, vec::Vec};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use kernel_core::abi::errno;
use kernel_core::gap_log::{self, GapLog, Kind};

/// Set once while the boot command line is read.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Per-process record of what has been reported. Accessed only through [`with_log`].
static mut LOG: GapLog = GapLog::new();

/// Refused `sendmsg` calls whose descriptors cannot be passed get a detail line, printed this
/// many times at most (contract K25). A process that sends many such descriptors cannot flood
/// the console.
const RIGHTS_DETAIL_LIMIT: u32 = 64;
/// Detail lines printed so far for [`rights_refused`].
static RIGHTS_DETAILS: AtomicU32 = AtomicU32::new(0);

/// Index of the path argument for each call whose missing path is reported.
fn path_argument(number: u64) -> Option<usize> {
    match number {
        // open, stat, lstat, access: the path is the first argument.
        2 | 4 | 6 | 21 => Some(0),
        // openat, newfstatat, faccessat, faccessat2: the path follows the directory.
        257 | 262 | 269 | 439 => Some(1),
        _ => None,
    }
}

/// Turns the option on or off. Called while the boot command line is read, before any
/// user process runs. Pid 1 is `/init`, so it starts with the comm `init`.
pub(super) fn enable(requested: bool) {
    ENABLED.store(requested, Ordering::Relaxed);
    if requested {
        with_log(|log| log.start(1, &gap_log::comm_from_path(b"/init")));
    }
}

/// Whether the option is on. The dispatcher checks this before copying system call
/// arguments, so the option costs nothing when it is off.
pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Called after each system call. `result` is what the caller receives, `args` are the
/// arguments it passed, and `tid` is the thread that made the call. `read_path` copies
/// a NUL-terminated path from user memory.
///
/// A call that switched to another thread (sleep, wait, a blocking read or recvmsg, a vfork
/// hand-off) returns that thread's saved result. It is not this call's refusal, and the
/// path would be read from the other address space, so such calls are skipped. The check
/// is per thread: a switch between threads of one process keeps the process id, so
/// comparing only processes logged other threads' saved results (HATOS: K25 measurement).
pub(super) fn observe(
    number: u64,
    args: [u64; 6],
    result: i64,
    tid: i32,
    read_path_bytes: fn(u64) -> Result<Vec<u8>, i64>,
) {
    if !ENABLED.load(Ordering::Relaxed) || super::user::current_tid() != tid {
        return;
    }
    let Some(error) = result.checked_neg().filter(|error| *error > 0) else {
        return;
    };
    // HATOS: options and the calls K25/K8 measure (ioctl, sendmsg, recvmsg, getsockopt, fcntl)
    // are named by `gap_log::option_name`, so their refusals are counted by errno as well.
    let (kind, name) = if let Some(name) = gap_log::option_name(number, args, error) {
        (Kind::Option, name)
    } else if error == errno::ENOSYS {
        (Kind::Syscall, format!("{number}"))
    } else if error == errno::ENOENT {
        let Some(index) = path_argument(number) else {
            return;
        };
        let Ok(path) = read_path_bytes(args[index]) else {
            return;
        };
        (Kind::Path, gap_log::encode_name(&path))
    } else {
        return;
    };
    let pid = current_pid();
    let line = with_log(|log| log.record(pid, kind, &name, gap_log::errno_name(error)));
    if let Some(Some(line)) = line {
        emit(&line);
    }
}

/// Called directly from `read_path` when a user path fails UTF-8 decoding (`EINVAL`, #455).
/// Recording at the decoder avoids misattributing unrelated `EINVAL` flag or mode refusals.
pub(super) fn invalid_utf8_path(path: &[u8]) {
    if !enabled() {
        return;
    }
    let pid = current_pid();
    let name = gap_log::encode_name(path);
    let line =
        with_log(|log| log.record(pid, Kind::Path, &name, gap_log::errno_name(errno::EINVAL)));
    if let Some(Some(line)) = line {
        emit(&line);
    }
}

/// Called when a user-mode fault terminates the active process (contract K8, #455).
pub(super) fn faulted(signal: i32) {
    if !enabled() {
        return;
    }
    let pid = current_pid();
    let name = format!("{signal}");
    let line =
        with_log(|log| log.record(pid, Kind::Fault, &name, gap_log::errno_name(errno::EFAULT)));
    if let Some(Some(line)) = line {
        emit(&line);
    }
}

/// Called when a fork, clone or execve is refused (contract K20). `number` is the call, `reason` a
/// class from `kernel_core::gap_log::reason`, and `error` the negative errno the call returns. The
/// line names the call and its class, so the count per cause is in the gap list. `detail` is
/// evaluated only when the key is new for this process, and its text follows on a
/// `HATOS process refusal:` line, which the gap grammar does not read.
pub(super) fn refused(number: u64, reason: &str, error: i64, detail: impl FnOnce() -> String) {
    if !enabled() {
        return;
    }
    let pid = current_pid();
    let errno = gap_log::errno_name(-error);
    let name = gap_log::refusal_name(number, reason);
    let line = with_log(|log| log.record(pid, Kind::Process, &name, errno));
    if let Some(Some(line)) = line {
        emit(&line);
        emit(&format!(
            "HATOS process refusal: call={number} reason={reason} errno={errno} pid={pid} {}",
            detail()
        ));
    }
}

/// Called when a `sendmsg` carries a descriptor the kernel cannot pass to another process
/// (contract K25). `file` names the kind of the refused file and `descriptor` is the number
/// the caller sent. The refusal itself is counted as `kind=option` by [`observe`]. This line
/// is a detail, not a gap line: the gap grammar does not read it. Only the first
/// [`RIGHTS_DETAIL_LIMIT`] refusals print.
pub(super) fn rights_refused(file: &str, descriptor: u64) {
    if !enabled() {
        return;
    }
    if RIGHTS_DETAILS.fetch_add(1, Ordering::Relaxed) < RIGHTS_DETAIL_LIMIT {
        emit(&format!(
            "HATOS rights refusal: pid={} fd={descriptor} file={file}",
            current_pid()
        ));
    }
}

/// Called when a process gains a new program image through exec.
pub(super) fn exec_image(path: &[u8]) {
    let comm = gap_log::comm_from_path(path);
    with_log(|log| log.exec(current_pid(), &comm));
}

/// Called when `parent` creates `child` by fork or vfork.
pub(super) fn forked(parent: i32, child: i32) {
    with_log(|log| log.fork(parent.cast_unsigned(), child.cast_unsigned()));
}

/// Called when the current process ends. Writes the count lines for its repeated keys
/// and reports any keys dropped past `KEYS_PER_PROCESS` (#455).
pub(super) fn exited() {
    let pid = current_pid();
    if let Some(summary) = with_log(|log| log.exit_summary(pid)) {
        for line in summary.lines {
            emit(&line);
        }
        if summary.dropped > 0 {
            emit(&gap_log::format_overflow(
                pid,
                &summary.comm,
                summary.dropped,
            ));
        }
    }
}

fn current_pid() -> u32 {
    super::user::current_pid().cast_unsigned()
}

fn emit(line: &str) {
    super::serial(&format!("{line}\r\n"));
}

/// Runs `use_log` on the table, or does nothing when the option is off.
fn with_log<T>(use_log: impl FnOnce(&mut GapLog) -> T) -> Option<T> {
    if !ENABLED.load(Ordering::Relaxed) {
        return None;
    }
    // SAFETY: Every caller runs inside the single-CPU syscall dispatcher, or on the boot
    // path before any user process exists. Nothing else holds a reference to LOG, and
    // `use_log` does not call back into this module.
    let log = unsafe { &mut *core::ptr::addr_of_mut!(LOG) };
    Some(use_log(log))
}
