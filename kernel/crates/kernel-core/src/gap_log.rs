//! Gap-list lines for the x86-64 kernel (contract K8 in
//! `specs/001-firefox-on-hatos/contracts/kernel-abi.md`).
//!
//! This module is pure logic. It formats one serial line per refused request in the
//! grammar of `specs/001-firefox-on-hatos/contracts/commands.md`, encodes each field so
//! that the grammar holds, and remembers what each process has already reported. The
//! x86-64 glue in `hatos-kernel/src/x86_64/gap_log.rs` supplies the events and writes
//! the returned lines to the serial console.
//!
//! Rules:
//! - The first refusal of a `(pid, kind, name, errno)` returns one line. The errno is part of
//!   the key, so one request that fails with two errnos has two keys, each counted apart.
//! - Later refusals of the same key are counted and return nothing.
//! - When the process ends, each key refused more than once returns its total as the
//!   same line with ` count=<n>` appended.
//! - A process tracks at most [`KEYS_PER_PROCESS`] distinct keys. Further new keys
//!   are counted in the process's dropped total and reported on exit so cap overflow
//!   is visible (#455).
//! - Each key keeps the comm it was first printed with, so a line and its count line
//!   always name the same process name, even after an `exec`.

extern crate alloc;

use crate::abi::errno;
use alloc::{format, string::String, vec::Vec};

/// Prefix that marks a gap line on the serial console.
pub const PREFIX: &str = "HATOS gap: ";
/// Most distinct keys tracked for one process before further keys are dropped. HATOS: raised
/// from 128 after the Firefox gap run reached 128 and hid the rest (issue #455).
pub const KEYS_PER_PROCESS: usize = 1024;
/// Longest `comm` the grammar accepts.
const COMM_MAX: usize = 15;
/// Longest encoded `name` the grammar accepts.
const NAME_MAX: usize = 4096;

/// The category of a refused request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A system call that returned `ENOSYS`.
    Syscall,
    /// An option the kernel refused, written as `<call>:<level>:<option>`.
    Option,
    /// A path that was not found or failed UTF-8 decoding.
    Path,
    /// A fatal user-mode fault, named by its signal number (contract K8, #455).
    Fault,
    /// A fork, clone or execve the kernel refused, named `<call>:<reason>` (see [`reason`]).
    /// HATOS: added for contract K20 so the cause of a refused fork is measured, not guessed.
    Process,
}

impl Kind {
    /// The `kind=` value in the log line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Syscall => "syscall",
            Self::Option => "option",
            Self::Path => "path",
            Self::Fault => "fault",
            Self::Process => "process",
        }
    }
}

/// Errno name for a positive error number, or `EUNKNOWN` for one not listed here.
#[must_use]
pub fn errno_name(value: i64) -> &'static str {
    match value {
        errno::EPERM => "EPERM",
        errno::ENOENT => "ENOENT",
        errno::ESRCH => "ESRCH",
        errno::EINTR => "EINTR",
        errno::EIO => "EIO",
        errno::EBADF => "EBADF",
        errno::EAGAIN => "EAGAIN",
        errno::ENOMEM => "ENOMEM",
        errno::EACCES => "EACCES",
        errno::EFAULT => "EFAULT",
        errno::EEXIST => "EEXIST",
        errno::ENOTDIR => "ENOTDIR",
        errno::EISDIR => "EISDIR",
        errno::EINVAL => "EINVAL",
        errno::ENFILE => "ENFILE",
        errno::EMFILE => "EMFILE",
        errno::ENOTTY => "ENOTTY",
        errno::E2BIG => "E2BIG",
        errno::ENOEXEC => "ENOEXEC",
        errno::ECHILD => "ECHILD",
        errno::ENOBUFS => "ENOBUFS",
        errno::ECONNREFUSED => "ECONNREFUSED",
        errno::ENOSPC => "ENOSPC",
        errno::ESPIPE => "ESPIPE",
        errno::EROFS => "EROFS",
        errno::EPIPE => "EPIPE",
        errno::ENAMETOOLONG => "ENAMETOOLONG",
        errno::ENOSYS => "ENOSYS",
        errno::ENOTEMPTY => "ENOTEMPTY",
        errno::ELOOP => "ELOOP",
        errno::EOPNOTSUPP => "EOPNOTSUPP",
        errno::ENOPROTOOPT => "ENOPROTOOPT",
        errno::EAFNOSUPPORT => "EAFNOSUPPORT",
        errno::ETIMEDOUT => "ETIMEDOUT",
        _ => "EUNKNOWN",
    }
}

/// Reason classes for a refused fork, clone or execve. The name of a [`Kind::Process`] line is
/// `<call>:<reason>`, so each class says which check refused the call. HATOS: added for K20.
pub mod reason {
    /// fork or clone while a vfork child is pending. The vfork gate is one global slot.
    pub const VFORK_PENDING: &str = "vfork-pending";
    /// The runnable queue (threads and processes) is at its limit (`RUNNABLE_LIMIT`).
    pub const RUNNABLE_LIMIT: &str = "runnable-limit";
    /// The process groups in the runnable queue, less exited children, reach `PROCESS_SLOTS`.
    pub const PROCESS_SLOTS: &str = "process-slots";
    /// Exited children that no parent has reaped reach `EXITED_LIMIT`.
    pub const EXITED_LIMIT: &str = "exited-limit";
    /// No process or task id is left in the counter.
    pub const PID_SPACE: &str = "pid-space";
    /// Reserving a slot in the runnable queue failed.
    pub const RESERVE: &str = "reserve";
    /// Creating the new empty address space failed.
    pub const SPACE: &str = "space";
    /// Copying the parent's address space into the new one failed.
    pub const COPY: &str = "copy";
    /// Saving the descriptor table for the new process failed.
    pub const FILES: &str = "files";
    /// The clone flags are not one the kernel implements.
    pub const FLAGS: &str = "flags";
    /// A pointer argument is not valid user memory.
    pub const ADDRESS: &str = "address";
    /// execve from a process that has other threads.
    pub const THREADED: &str = "threaded";
    /// execve from pid 1, which never execs.
    pub const PID_ONE: &str = "pid-1";
    /// Reading or measuring the argument and environment vectors failed.
    pub const ARGUMENTS: &str = "arguments";
    /// Reading, validating or loading the program image failed.
    pub const LOAD: &str = "load";
}

/// The name of a [`Kind::Process`] line: the call number and its reason class.
#[must_use]
pub fn refusal_name(call: u64, reason: &str) -> String {
    format!("{call}:{reason}")
}

/// Call numbers (x86-64 Linux) whose refusals are logged as `kind=option` (contracts K8 and
/// K25). HATOS: K25 added the four socket and descriptor calls, so their refusals are measured.
pub mod call {
    /// ioctl. An unsupported request refused with ENOTTY, EOPNOTSUPP or ENOSYS is named
    /// `16:0:<request>` (low 32 bits, matching Linux `unsigned int request`, #455).
    pub const IOCTL: u64 = 16;
    /// setsockopt. An option refused with ENOPROTOOPT is named `54:<level>:<option>`.
    pub const SETSOCKOPT: u64 = 54;
    /// getsockopt. An option refused with ENOPROTOOPT is named `55:<level>:<option>`.
    pub const GETSOCKOPT: u64 = 55;
    /// sendmsg. Any refusal is named `46:0:<flags>`.
    pub const SENDMSG: u64 = 46;
    /// recvmsg. Any refusal is named `47:0:<flags>`.
    pub const RECVMSG: u64 = 47;
    /// fcntl. Any refusal is named `72:<command>:<argument>`.
    pub const FCNTL: u64 = 72;
    /// prctl. Unknown options are named `157:0:<option>`.
    pub const PRCTL: u64 = 157;
    /// `arch_prctl`. A code the kernel does not implement is named `158:0:<code>`.
    pub const ARCH_PRCTL: u64 = 158;
    /// getitimer. `ITIMER_VIRTUAL` or `ITIMER_PROF` refused with EINVAL is named `36:0:<which>`
    /// (K29).
    pub const GETITIMER: u64 = 36;
    /// setitimer. `ITIMER_VIRTUAL` or `ITIMER_PROF` refused with EINVAL is named `38:0:<which>`
    /// (K29).
    pub const SETITIMER: u64 = 38;
}

/// The option name for a refused call that K8 and K25 log as `kind=option`, or `None` when the
/// call and errno are not one of those refusals. `args` are the call's arguments and `error` the
/// positive errno the call returned. The name is `<call>:<level>:<option>` in decimal, so the
/// call number comes first and a call with no level uses 0 (contract K8).
#[must_use]
pub fn option_name(number: u64, args: [u64; 6], error: i64) -> Option<String> {
    let (level, option) = match (number, error) {
        (call::IOCTL, errno::ENOTTY | errno::EOPNOTSUPP | errno::ENOSYS) => {
            (0, args[1] & 0xffff_ffff)
        }
        (call::PRCTL, errno::ENOSYS | errno::EOPNOTSUPP) | (call::ARCH_PRCTL, errno::EINVAL) => {
            (0, args[0])
        }
        (call::SETSOCKOPT | call::GETSOCKOPT, errno::ENOPROTOOPT) | (call::FCNTL, _) => {
            (args[1], args[2])
        }
        (call::SENDMSG | call::RECVMSG, _) => (0, args[2]),
        // HATOS: K29. Only the timers the kernel does not implement are named. A bad timeval for
        // ITIMER_REAL is also EINVAL, but that is the rule the caller broke, so it is not a gap.
        (call::SETITIMER | call::GETITIMER, errno::EINVAL) if matches!(args[0], 1 | 2) => {
            (0, args[0])
        }
        _ => return None,
    };
    Some(format!("{number}:{level}:{option}"))
}

/// Whether a byte may appear unescaped in a gap-line field.
const fn is_graphic(byte: u8) -> bool {
    matches!(byte, 0x21..=0x7e)
}

fn hex_digit(nibble: u8) -> char {
    char::from(b"0123456789ABCDEF"[usize::from(nibble & 0xf)])
}

/// Encodes a raw path as one printable word.
///
/// Bytes outside `0x21..=0x7e`, and `%` itself, become `%XX` with uppercase hex, so
/// the encoding is reversible. An empty path becomes `%00`; a raw NUL never reaches
/// this function because paths come from C strings. The result is cut to 4096 bytes.
#[must_use]
pub fn encode_name(raw: &[u8]) -> String {
    if raw.is_empty() {
        return String::from("%00");
    }
    let mut out = String::new();
    for &byte in raw {
        if is_graphic(byte) && byte != b'%' {
            if out.len() + 1 > NAME_MAX {
                break;
            }
            out.push(char::from(byte));
        } else {
            // Never cut an escape in half: stop instead of writing a partial one.
            if out.len() + 3 > NAME_MAX {
                break;
            }
            out.push('%');
            out.push(hex_digit(byte >> 4));
            out.push(hex_digit(byte));
        }
    }
    out
}

/// Sanitises a process name: bytes outside `0x21..=0x7e` become `_`, the result is cut
/// to 15 bytes, and an empty name becomes `unknown`.
#[must_use]
pub fn comm_name(raw: &[u8]) -> String {
    let out: String = raw
        .iter()
        .take(COMM_MAX)
        .map(|&byte| {
            if is_graphic(byte) {
                char::from(byte)
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() {
        String::from("unknown")
    } else {
        out
    }
}

/// The `comm` for an executable path: its last component, sanitised by [`comm_name`].
#[must_use]
pub fn comm_from_path(path: &[u8]) -> String {
    let last = path.rsplit(|&byte| byte == b'/').next().unwrap_or(&[]);
    comm_name(last)
}

/// Formats one gap line without a line terminator.
///
/// `name` and `comm` must already satisfy the grammar, as returned by [`encode_name`]
/// and [`comm_name`]. `count`, when given, is at least 1 and is appended as ` count=<n>`.
#[must_use]
pub fn format_line(
    kind: Kind,
    name: &str,
    errno: &str,
    pid: u32,
    comm: &str,
    count: Option<u64>,
) -> String {
    let line = format!(
        "{PREFIX}kind={} name={name} result={errno} pid={pid} comm={comm}",
        kind.as_str()
    );
    match count {
        Some(count) => format!("{line} count={count}"),
        None => line,
    }
}

/// Formats the diagnostic overflow line emitted on process exit when new keys were
/// dropped past [`KEYS_PER_PROCESS`] (#455). Uses its own prefix so the gap grammar
/// parser ignores it while operators can see the exact dropped count.
#[must_use]
pub fn format_overflow(pid: u32, comm: &str, dropped: u64) -> String {
    format!("HATOS gap overflow: pid={pid} comm={comm} dropped={dropped}")
}

/// Summary returned by [`GapLog::exit_summary`] when a process exits.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ExitSummary {
    /// Final `count=<n>` gap lines for keys refused more than once.
    pub lines: Vec<String>,
    /// Number of new-key refusals dropped past [`KEYS_PER_PROCESS`] (or OOM).
    pub dropped: u64,
    /// Final process `comm`.
    pub comm: String,
}

/// Per-process record of which requests were already reported.
#[derive(Debug, Default)]
pub struct GapLog {
    processes: Vec<Process>,
}

#[derive(Debug)]
struct Process {
    pid: u32,
    comm: String,
    keys: Vec<Key>,
    dropped: u64,
}

#[derive(Debug)]
struct Key {
    kind: Kind,
    name: String,
    errno: &'static str,
    comm: String,
    count: u64,
}

impl GapLog {
    /// An empty log with no processes.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            processes: Vec::new(),
        }
    }

    /// Start tracking `pid` with the given comm, which must come from [`comm_name`] or
    /// [`comm_from_path`]. Replaces any earlier entry for `pid`. If memory for the
    /// table cannot be reserved, the process is not tracked.
    pub fn start(&mut self, pid: u32, comm: &str) {
        let process = Process {
            pid,
            comm: String::from(comm),
            keys: Vec::new(),
            dropped: 0,
        };
        if let Some(index) = self.position(pid) {
            self.processes[index] = process;
        } else if self.processes.try_reserve(1).is_ok() {
            self.processes.push(process);
        }
    }

    /// Give a forked child its parent's comm and an empty key table.
    pub fn fork(&mut self, parent: u32, child: u32) {
        let comm = self.position(parent).map_or_else(
            || String::from("unknown"),
            |index| self.processes[index].comm.clone(),
        );
        self.start(child, &comm);
    }

    /// Replace the comm used for keys first refused after this call. Keys already
    /// reported keep the comm they were printed with, so each key's lines agree.
    pub fn exec(&mut self, pid: u32, comm: &str) {
        if let Some(process) = self.process_mut(pid) {
            process.comm = String::from(comm);
        }
    }

    /// Record one refused request. Returns the line to print when the key is new.
    /// `name` must already be encoded, as returned by [`encode_name`].
    pub fn record(
        &mut self,
        pid: u32,
        kind: Kind,
        name: &str,
        errno: &'static str,
    ) -> Option<String> {
        let process = self.process_mut(pid)?;
        if let Some(key) = process
            .keys
            .iter_mut()
            .find(|key| key.kind == kind && key.name == name && key.errno == errno)
        {
            key.count = key.count.saturating_add(1);
            return None;
        }
        if process.keys.len() >= KEYS_PER_PROCESS {
            process.dropped = process.dropped.saturating_add(1);
            return None;
        }
        if process.keys.try_reserve(1).is_err() {
            process.dropped = process.dropped.saturating_add(1);
            return None;
        }
        let comm = process.comm.clone();
        let line = format_line(kind, name, errno, pid, &comm, None);
        process.keys.push(Key {
            kind,
            name: String::from(name),
            errno,
            comm,
            count: 1,
        });
        Some(line)
    }

    /// Number of new-key refusals dropped for `pid` beyond [`KEYS_PER_PROCESS`].
    #[must_use]
    pub fn dropped(&self, pid: u32) -> u64 {
        self.position(pid)
            .map_or(0, |index| self.processes[index].dropped)
    }

    /// End `pid`: forget it and return the count lines together with any dropped-key
    /// overflow count (#455).
    pub fn exit_summary(&mut self, pid: u32) -> ExitSummary {
        let Some(index) = self.position(pid) else {
            return ExitSummary::default();
        };
        let process = self.processes.swap_remove(index);
        let lines = process
            .keys
            .iter()
            .filter(|key| key.count >= 2)
            .map(|key| {
                format_line(
                    key.kind,
                    &key.name,
                    key.errno,
                    pid,
                    &key.comm,
                    Some(key.count),
                )
            })
            .collect();
        ExitSummary {
            lines,
            dropped: process.dropped,
            comm: process.comm,
        }
    }

    /// End `pid`: forget it and return the count line for each key refused more than
    /// once, in the order the keys were first seen.
    pub fn exit(&mut self, pid: u32) -> Vec<String> {
        self.exit_summary(pid).lines
    }

    fn position(&self, pid: u32) -> Option<usize> {
        self.processes.iter().position(|process| process.pid == pid)
    }

    /// The entry for `pid`, created with the comm `unknown` if it was never started.
    fn process_mut(&mut self, pid: u32) -> Option<&mut Process> {
        let index = if let Some(index) = self.position(pid) {
            index
        } else {
            self.processes.try_reserve(1).ok()?;
            self.processes.push(Process {
                pid,
                comm: String::from("unknown"),
                keys: Vec::new(),
                dropped: 0,
            });
            self.processes.len() - 1
        };
        self.processes.get_mut(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::{format, vec};

    #[test]
    fn names_that_are_already_printable_are_unchanged() {
        assert_eq!(encode_name(b"/proc/self/fd/3"), "/proc/self/fd/3");
    }

    #[test]
    fn spaces_and_percent_signs_are_percent_encoded() {
        assert_eq!(encode_name(b"a b%c"), "a%20b%25c");
    }

    #[test]
    fn bytes_outside_printable_ascii_are_uppercase_hex() {
        assert_eq!(encode_name(&[b'x', 0xff, 0x7f]), "x%FF%7F");
    }

    #[test]
    fn an_empty_path_is_written_as_percent_zero_zero() {
        assert_eq!(encode_name(b""), "%00");
    }

    #[test]
    fn an_encoded_name_is_cut_to_4096_bytes() {
        let long = vec![b'a'; 5000];
        let encoded = encode_name(&long);
        assert_eq!(encoded.len(), NAME_MAX);
        assert!(encoded.bytes().all(|byte| byte == b'a'));
    }

    #[test]
    fn a_name_cut_inside_an_escape_is_not_left_half_written() {
        // 4095 printable bytes, then a byte that would encode to three characters.
        let mut raw = vec![b'a'; 4095];
        raw.push(b' ');
        let encoded = encode_name(&raw);
        assert!(encoded.len() <= NAME_MAX);
        assert!(!encoded.ends_with('%'));
        assert!(!encoded.ends_with("%2"));
    }

    #[test]
    fn comm_replaces_spaces_and_bytes_outside_printable_ascii() {
        assert_eq!(comm_name(b"my app"), "my_app");
        assert_eq!(comm_name(&[b'a', 0x01, b'b']), "a_b");
    }

    #[test]
    fn comm_is_cut_to_fifteen_bytes() {
        assert_eq!(comm_name(b"sixteen-chars!!!"), "sixteen-chars!!");
    }

    #[test]
    fn an_empty_comm_is_unknown() {
        assert_eq!(comm_name(b""), "unknown");
    }

    #[test]
    fn comm_from_path_is_the_last_component() {
        assert_eq!(
            comm_from_path(b"/usr/lib/firefox/firefox-bin"),
            "firefox-bin"
        );
        assert_eq!(comm_from_path(b"/init"), "init");
        assert_eq!(comm_from_path(b"init"), "init");
    }

    #[test]
    fn comm_from_a_path_ending_in_a_slash_is_unknown() {
        assert_eq!(comm_from_path(b"/usr/bin/"), "unknown");
        assert_eq!(comm_from_path(b"/"), "unknown");
    }

    #[test]
    fn errno_names_cover_the_refusals_the_kernel_reports() {
        assert_eq!(errno_name(38), "ENOSYS");
        assert_eq!(errno_name(2), "ENOENT");
        assert_eq!(errno_name(95), "EOPNOTSUPP");
        assert_eq!(errno_name(22), "EINVAL");
        assert_eq!(errno_name(92), "ENOPROTOOPT");
        assert_eq!(errno_name(999), "EUNKNOWN");
    }

    #[test]
    fn a_syscall_line_has_the_contract_fields_in_order() {
        assert_eq!(
            format_line(Kind::Syscall, "9999", "ENOSYS", 1, "init", None),
            "HATOS gap: kind=syscall name=9999 result=ENOSYS pid=1 comm=init"
        );
    }

    #[test]
    fn a_count_is_appended_after_the_comm() {
        assert_eq!(
            format_line(Kind::Path, "/missing", "ENOENT", 40, "WebContent", Some(3)),
            "HATOS gap: kind=path name=/missing result=ENOENT pid=40 comm=WebContent count=3"
        );
    }

    #[test]
    fn an_option_name_is_written_as_given() {
        assert_eq!(
            format_line(Kind::Option, "157:0:9999", "ENOSYS", 1, "init", None),
            "HATOS gap: kind=option name=157:0:9999 result=ENOSYS pid=1 comm=init"
        );
    }

    #[test]
    fn the_first_refusal_prints_and_repeats_are_counted_until_exit() {
        let mut log = GapLog::new();
        log.start(1, "init");
        let first = log.record(1, Kind::Syscall, "9999", "ENOSYS");
        assert_eq!(
            first.as_deref(),
            Some("HATOS gap: kind=syscall name=9999 result=ENOSYS pid=1 comm=init")
        );
        assert_eq!(log.record(1, Kind::Syscall, "9999", "ENOSYS"), None);
        assert_eq!(log.record(1, Kind::Syscall, "9999", "ENOSYS"), None);
        assert_eq!(
            log.exit(1),
            vec!["HATOS gap: kind=syscall name=9999 result=ENOSYS pid=1 comm=init count=3"]
        );
    }

    #[test]
    fn a_key_refused_once_prints_no_count_line() {
        let mut log = GapLog::new();
        log.start(1, "init");
        assert!(log.record(1, Kind::Path, "/x", "ENOENT").is_some());
        assert_eq!(log.exit(1), Vec::<String>::new());
    }

    #[test]
    fn the_same_name_in_another_process_is_its_own_first_refusal() {
        let mut log = GapLog::new();
        log.start(1, "init");
        log.start(2, "sh");
        assert!(log.record(1, Kind::Syscall, "9999", "ENOSYS").is_some());
        let second = log.record(2, Kind::Syscall, "9999", "ENOSYS");
        assert_eq!(
            second.as_deref(),
            Some("HATOS gap: kind=syscall name=9999 result=ENOSYS pid=2 comm=sh")
        );
    }

    #[test]
    fn the_same_name_under_another_kind_is_a_separate_key() {
        let mut log = GapLog::new();
        log.start(1, "init");
        assert!(log.record(1, Kind::Syscall, "157", "ENOSYS").is_some());
        assert!(log.record(1, Kind::Option, "157", "ENOSYS").is_some());
    }

    #[test]
    fn a_fork_child_takes_the_parent_comm() {
        let mut log = GapLog::new();
        log.start(1, "init");
        log.fork(1, 2);
        let line = log.record(2, Kind::Path, "/x", "ENOENT");
        assert_eq!(
            line.as_deref(),
            Some("HATOS gap: kind=path name=/x result=ENOENT pid=2 comm=init")
        );
    }

    #[test]
    fn exec_changes_the_comm_for_new_keys_only() {
        let mut log = GapLog::new();
        log.start(1, "init");
        assert!(log.record(1, Kind::Path, "/x", "ENOENT").is_some());
        log.exec(1, "sh");
        // Already reported: still deduplicated, so no second first line.
        assert_eq!(log.record(1, Kind::Path, "/x", "ENOENT"), None);
        // New key after exec uses the new comm.
        assert_eq!(
            log.record(1, Kind::Path, "/y", "ENOENT").as_deref(),
            Some("HATOS gap: kind=path name=/y result=ENOENT pid=1 comm=sh")
        );
        // The count line for the old key keeps the comm it was printed with.
        assert_eq!(
            log.exit(1),
            vec!["HATOS gap: kind=path name=/x result=ENOENT pid=1 comm=init count=2"]
        );
    }

    #[test]
    fn a_process_never_started_is_tracked_as_unknown() {
        let mut log = GapLog::new();
        assert_eq!(
            log.record(7, Kind::Syscall, "1", "ENOSYS").as_deref(),
            Some("HATOS gap: kind=syscall name=1 result=ENOSYS pid=7 comm=unknown")
        );
    }

    #[test]
    fn exit_forgets_the_process() {
        let mut log = GapLog::new();
        log.start(1, "init");
        assert!(log.record(1, Kind::Syscall, "9999", "ENOSYS").is_some());
        assert!(log.record(1, Kind::Syscall, "9999", "ENOSYS").is_none());
        let _ = log.exit(1);
        assert_eq!(log.exit(1), Vec::<String>::new());
    }

    #[test]
    fn a_process_stops_tracking_new_keys_at_the_limit_but_still_counts_old_ones() {
        let mut log = GapLog::new();
        log.start(1, "init");
        for number in 0..KEYS_PER_PROCESS {
            assert!(
                log.record(1, Kind::Syscall, &format!("{number}"), "ENOSYS")
                    .is_some()
            );
        }
        assert_eq!(log.record(1, Kind::Syscall, "5000", "ENOSYS"), None);
        assert_eq!(log.record(1, Kind::Syscall, "5001", "ENOSYS"), None);
        assert_eq!(log.record(1, Kind::Syscall, "0", "ENOSYS"), None);
        assert_eq!(log.dropped(1), 2);
        let summary = log.exit_summary(1);
        assert_eq!(
            summary.lines,
            vec!["HATOS gap: kind=syscall name=0 result=ENOSYS pid=1 comm=init count=2"]
        );
        assert_eq!(summary.dropped, 2);
        assert_eq!(summary.comm, "init");
        assert_eq!(
            format_overflow(1, &summary.comm, summary.dropped),
            "HATOS gap overflow: pid=1 comm=init dropped=2"
        );
    }

    #[test]
    fn fault_kind_and_enotty_match_gap_grammar() {
        assert_eq!(Kind::Fault.as_str(), "fault");
        assert_eq!(errno_name(errno::ENOTTY), "ENOTTY");
        assert_eq!(
            format_line(Kind::Fault, "11", "EFAULT", 9, "firefox-bin", None),
            "HATOS gap: kind=fault name=11 result=EFAULT pid=9 comm=firefox-bin"
        );
    }

    #[test]
    fn a_process_prints_every_distinct_key_it_is_given_up_to_the_limit() {
        // The Firefox gap run refused 128 distinct requests from one process and stopped
        // there, so the old limit hid the rest (issue #455). A process with 200 distinct
        // keys must keep all of them.
        let mut log = GapLog::new();
        log.start(1, "init");
        for number in 0..200 {
            assert!(
                log.record(1, Kind::Syscall, &format!("{number}"), "ENOSYS")
                    .is_some(),
                "key {number} was not printed"
            );
        }
    }

    #[test]
    fn every_printed_line_matches_the_grammar_limits() {
        let mut log = GapLog::new();
        log.start(1, &comm_from_path(b"/usr/bin/a very long program name"));
        let raw_path = [b'/', b' ', 0xe9, b'x'];
        let name = encode_name(&raw_path);
        let line = log
            .record(1, Kind::Path, &name, "ENOENT")
            .expect("first refusal prints");
        assert_eq!(
            line,
            "HATOS gap: kind=path name=/%20%E9x result=ENOENT pid=1 comm=a_very_long_pro"
        );
    }
}

#[cfg(test)]
mod process_refusal_tests {
    use super::*;
    use alloc::vec::Vec;

    #[test]
    fn a_process_refusal_is_named_by_its_call_and_reason_class() {
        assert_eq!(refusal_name(57, reason::VFORK_PENDING), "57:vfork-pending");
        assert_eq!(refusal_name(59, reason::LOAD), "59:load");
    }

    #[test]
    fn a_process_refusal_line_has_the_contract_fields_in_order() {
        assert_eq!(
            format_line(
                Kind::Process,
                &refusal_name(57, reason::RUNNABLE_LIMIT),
                "EAGAIN",
                151,
                "firefox-esr",
                None
            ),
            "HATOS gap: kind=process name=57:runnable-limit result=EAGAIN pid=151 comm=firefox-esr"
        );
    }

    #[test]
    fn the_process_kind_is_written_as_process() {
        assert_eq!(Kind::Process.as_str(), "process");
    }

    #[test]
    fn enfile_has_its_errno_name() {
        assert_eq!(errno_name(23), "ENFILE");
    }

    #[test]
    fn errnos_that_exec_and_socket_calls_return_are_named() {
        // The before run of K20 logged one refused execve as EUNKNOWN (issue #481).
        assert_eq!(errno_name(8), "ENOEXEC");
        assert_eq!(errno_name(7), "E2BIG");
        assert_eq!(errno_name(10), "ECHILD");
        assert_eq!(errno_name(105), "ENOBUFS");
        assert_eq!(errno_name(111), "ECONNREFUSED");
    }

    #[test]
    fn every_reason_class_is_a_printable_word_without_spaces() {
        let reasons = [
            reason::VFORK_PENDING,
            reason::RUNNABLE_LIMIT,
            reason::PROCESS_SLOTS,
            reason::PID_SPACE,
            reason::RESERVE,
            reason::SPACE,
            reason::COPY,
            reason::FILES,
            reason::FLAGS,
            reason::ADDRESS,
            reason::THREADED,
            reason::PID_ONE,
            reason::ARGUMENTS,
            reason::LOAD,
        ];
        let mut seen: Vec<&str> = Vec::new();
        for class in reasons {
            assert!(!class.is_empty() && class.len() <= 24, "{class}");
            assert!(
                class
                    .bytes()
                    .all(|byte| (0x21..=0x7e).contains(&byte) && byte != b':'),
                "{class}"
            );
            assert!(!seen.contains(&class), "{class} is named twice");
            seen.push(class);
        }
    }
}

#[cfg(test)]
mod option_name_tests {
    use super::*;
    use crate::abi::errno;
    use alloc::vec;

    #[test]
    fn a_refused_sendmsg_is_named_by_its_flags() {
        // MSG_DONTWAIT | MSG_NOSIGNAL: the flags a non-blocking IPC send passes.
        assert_eq!(
            option_name(call::SENDMSG, [5, 0, 0x4040, 0, 0, 0], errno::EOPNOTSUPP).as_deref(),
            Some("46:0:16448")
        );
    }

    #[test]
    fn a_refused_recvmsg_is_named_by_its_flags() {
        assert_eq!(
            option_name(call::RECVMSG, [5, 0, 0x40, 0, 0, 0], errno::EOPNOTSUPP).as_deref(),
            Some("47:0:64")
        );
    }

    #[test]
    fn a_refused_getsockopt_is_named_by_level_and_option() {
        // getsockopt(fd, SOL_SOCKET, SO_SNDBUF, ...) is refused with ENOPROTOOPT.
        assert_eq!(
            option_name(call::GETSOCKOPT, [5, 1, 7, 0, 0, 0], errno::ENOPROTOOPT).as_deref(),
            Some("55:1:7")
        );
    }

    #[test]
    fn a_refused_ioctl_is_named_by_its_32_bit_request_code() {
        // Unknown ioctl refused with ENOTTY, EOPNOTSUPP or ENOSYS is logged as 16:0:<req>.
        assert_eq!(
            option_name(call::IOCTL, [5, 0x5499, 0, 0, 0, 0], errno::ENOTTY).as_deref(),
            Some("16:0:21657")
        );
        // Sign-extended 64-bit C int ioctl requests are masked to 32 bits.
        assert_eq!(
            option_name(
                call::IOCTL,
                [5, 0xffff_ffff_8004_1234, 0, 0, 0, 0],
                errno::EOPNOTSUPP
            )
            .as_deref(),
            Some("16:0:2147750452")
        );
        assert_eq!(
            option_name(call::IOCTL, [5, 0x5499, 0, 0, 0, 0], errno::ENOSYS).as_deref(),
            Some("16:0:21657")
        );
        // Bad user pointer on a known ioctl is EFAULT, not an unknown request gap.
        assert_eq!(
            option_name(call::IOCTL, [5, 0x5401, 0, 0, 0, 0], errno::EFAULT),
            None
        );
    }

    #[test]
    fn a_refused_fcntl_is_named_by_its_command_and_argument() {
        // fcntl(fd, F_SETFL, O_NONBLOCK) refused with EINVAL.
        assert_eq!(
            option_name(call::FCNTL, [5, 4, 0x800, 0, 0, 0], errno::EINVAL).as_deref(),
            Some("72:4:2048")
        );
    }

    #[test]
    fn the_existing_option_names_are_unchanged() {
        assert_eq!(
            option_name(call::PRCTL, [9999, 0, 0, 0, 0, 0], errno::ENOSYS).as_deref(),
            Some("157:0:9999")
        );
        assert_eq!(
            option_name(call::PRCTL, [9999, 0, 0, 0, 0, 0], errno::EOPNOTSUPP).as_deref(),
            Some("157:0:9999")
        );
        assert_eq!(
            option_name(call::SETSOCKOPT, [5, 1, 32767, 0, 4, 0], errno::ENOPROTOOPT).as_deref(),
            Some("54:1:32767")
        );
        assert_eq!(
            option_name(call::ARCH_PRCTL, [30583, 0, 0, 0, 0, 0], errno::EINVAL).as_deref(),
            Some("158:0:30583")
        );
    }

    #[test]
    fn a_refused_itimer_virtual_or_prof_is_named_by_its_which() {
        // setitimer(ITIMER_VIRTUAL) and setitimer(ITIMER_PROF) are refused with EINVAL (K29).
        assert_eq!(
            option_name(call::SETITIMER, [1, 0, 0, 0, 0, 0], errno::EINVAL).as_deref(),
            Some("38:0:1")
        );
        assert_eq!(
            option_name(call::SETITIMER, [2, 0, 0, 0, 0, 0], errno::EINVAL).as_deref(),
            Some("38:0:2")
        );
        assert_eq!(
            option_name(call::GETITIMER, [1, 0, 0, 0, 0, 0], errno::EINVAL).as_deref(),
            Some("36:0:1")
        );
    }

    #[test]
    fn an_itimer_real_refusal_is_not_an_option_line() {
        // ITIMER_REAL refused for a bad timeval is an EINVAL the timer rules give, not a gap.
        assert_eq!(
            option_name(call::SETITIMER, [0, 0, 0, 0, 0, 0], errno::EINVAL),
            None
        );
        assert_eq!(
            option_name(call::SETITIMER, [1, 0, 0, 0, 0, 0], errno::ENOSYS),
            None
        );
    }

    #[test]
    fn a_getsockopt_refused_with_another_errno_is_not_an_option_line() {
        assert_eq!(
            option_name(call::GETSOCKOPT, [5, 1, 7, 0, 0, 0], errno::EFAULT),
            None
        );
    }

    #[test]
    fn a_send_refused_with_eagain_is_still_named() {
        // A full non-blocking socket returns EAGAIN, which is a refusal too.
        assert_eq!(
            option_name(call::SENDMSG, [5, 0, 0x40, 0, 0, 0], errno::EAGAIN).as_deref(),
            Some("46:0:64")
        );
    }

    #[test]
    fn other_calls_have_no_option_name() {
        // read(2) returning EOPNOTSUPP is not an option refusal.
        assert_eq!(option_name(0, [5, 0, 0, 0, 0, 0], errno::EOPNOTSUPP), None);
    }

    #[test]
    fn the_same_option_with_another_errno_is_its_own_key() {
        let mut log = GapLog::new();
        log.start(1, "init");
        assert_eq!(
            log.record(1, Kind::Option, "46:0:64", "EAGAIN").as_deref(),
            Some("HATOS gap: kind=option name=46:0:64 result=EAGAIN pid=1 comm=init")
        );
        assert!(
            log.record(1, Kind::Option, "46:0:64", "EOPNOTSUPP")
                .is_some()
        );
        assert_eq!(log.record(1, Kind::Option, "46:0:64", "EAGAIN"), None);
        assert_eq!(
            log.exit(1),
            vec!["HATOS gap: kind=option name=46:0:64 result=EAGAIN pid=1 comm=init count=2"]
        );
    }
}
