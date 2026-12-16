//! Pure-Rust POSIX job-control signal and `wait4`/`waitid` status helpers.

use crate::abi::{errno, proc, signal};

/// Bitmask of all four POSIX job-control stop signals (`SIGSTOP`, `SIGTSTP`, `SIGTTIN`, `SIGTTOU`).
pub const STOP_SIGNAL_MASK: u64 = (1u64 << (signal::SIGSTOP - 1))
    | (1u64 << (signal::SIGTSTP - 1))
    | (1u64 << (signal::SIGTTIN - 1))
    | (1u64 << (signal::SIGTTOU - 1));

/// Bitmask of signals that can never be caught, blocked, or ignored (`SIGKILL`, `SIGSTOP`).
pub const UNMASKABLE_SIGNAL_MASK: u64 =
    (1u64 << (proc::SIGKILL - 1)) | (1u64 << (signal::SIGSTOP - 1));

/// Return `true` if `sig` is one of `SIGSTOP`, `SIGTSTP`, `SIGTTIN`, or `SIGTTOU`.
#[must_use]
pub const fn is_stop_signal(sig: u32) -> bool {
    matches!(
        sig,
        signal::SIGSTOP | signal::SIGTSTP | signal::SIGTTIN | signal::SIGTTOU
    )
}

/// Return `true` if `sig` is ignored by default (`SIGCONT`, `SIGCHLD`, `SIGURG`, `SIGWINCH`).
#[must_use]
pub const fn is_default_ignored(sig: u32) -> bool {
    matches!(
        sig,
        signal::SIGCONT | signal::SIGCHLD | signal::SIGURG | signal::SIGWINCH
    )
}

/// Queue `sig` into `pending`, applying POSIX stop/continue mutual cancellation:
/// - `SIGCONT` discards all pending stop signals.
/// - Any stop signal discards a pending `SIGCONT`.
pub const fn queue_signal_bits(pending: &mut u64, sig: u32) {
    if sig == 0 || sig > 64 {
        return;
    }
    if sig == signal::SIGCONT {
        *pending &= !STOP_SIGNAL_MASK;
    } else if is_stop_signal(sig) {
        *pending &= !(1u64 << (signal::SIGCONT - 1));
    }
    *pending |= 1u64 << (sig - 1);
}

/// Encode a `wait4` stopped status (`WIFSTOPPED` true, `WSTOPSIG == sig`).
#[must_use]
pub const fn encode_wait_stopped(sig: u32) -> i32 {
    ((sig & 0xff).cast_signed() << 8) | 0x7f
}

/// Encode a `wait4` continued status (`WIFCONTINUED` true = `0xffff`).
#[must_use]
pub const fn encode_wait_continued() -> i32 {
    0xffff
}

/// Decode a Linux `wait4` status into `(si_code, si_status)` for `waitid` `siginfo_t`.
#[must_use]
pub const fn wait_status_to_siginfo(status: i32) -> (i32, i32) {
    if status == 0xffff {
        (signal::CLD_CONTINUED, signal::SIGCONT.cast_signed())
    } else if (status & 0xff) == 0x7f {
        (signal::CLD_STOPPED, (status >> 8) & 0xff)
    } else if status.trailing_zeros() >= 7 {
        (signal::CLD_EXITED, (status >> 8) & 0xff)
    } else {
        (signal::CLD_KILLED, status & 0x7f)
    }
}

/// Parsed event selection flags shared by `wait4` and `waitid`.
#[expect(
    clippy::struct_excessive_bools,
    reason = "Independent wait4/waitid event selection and mode flags"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitEventFlags {
    pub exited: bool,
    pub stopped: bool,
    pub continued: bool,
    pub wnohang: bool,
    pub nowait: bool,
}

impl WaitEventFlags {
    /// Parse `wait4(2)` options (`WNOHANG`, `WUNTRACED`, `WCONTINUED`).
    #[must_use]
    pub const fn from_wait4_options(options: u64) -> Self {
        Self {
            exited: true,
            stopped: (options & proc::WUNTRACED) != 0,
            continued: (options & proc::WCONTINUED) != 0,
            wnohang: (options & proc::WNOHANG) != 0,
            nowait: false,
        }
    }

    /// Parse `waitid(2)` options (`WEXITED`, `WSTOPPED`, `WCONTINUED`, `WNOHANG`, `WNOWAIT`).
    ///
    /// # Errors
    /// Returns `-EINVAL` if none of `WEXITED`, `WSTOPPED`, or `WCONTINUED` is specified.
    pub const fn from_waitid_options(options: u64) -> Result<Self, i64> {
        let exited = (options & proc::WEXITED) != 0;
        let stopped = (options & proc::WSTOPPED) != 0;
        let continued = (options & proc::WCONTINUED) != 0;
        if !exited && !stopped && !continued {
            return Err(-errno::EINVAL);
        }
        Ok(Self {
            exited,
            stopped,
            continued,
            wnohang: (options & proc::WNOHANG) != 0,
            nowait: (options & proc::WNOWAIT) != 0,
        })
    }
}

/// Determine whether process group `pgid` in session `sid` is orphaned.
///
/// Each element in `live_procs` is `(tgid, ppid, pgid, sid)` of a non-zombie process.
/// A process group is orphaned iff no member has a live parent in the same session
/// whose process group differs from `pgid` (and `parent.tgid != member.tgid`).
#[must_use]
pub fn is_orphaned_pgrp(pgid: u32, sid: u32, live_procs: &[(u32, u32, u32, u32)]) -> bool {
    if pgid == 0 {
        return false;
    }
    let mut has_member = false;
    for &(pid, ppid, m_pgid, m_sid) in live_procs {
        if m_pgid != pgid || m_sid != sid {
            continue;
        }
        has_member = true;
        if ppid != 0
            && ppid != pid
            && live_procs
                .iter()
                .any(|&(p_pid, _, p_pgid, p_sid)| p_pid == ppid && p_sid == sid && p_pgid != pgid)
        {
            return false;
        }
    }
    has_member
}

/// `waitid` `idtype`: any child (`P_ALL`), one child by pid (`P_PID`), or a child in a process
/// group (`P_PGID`).
pub const P_ALL: u64 = 0;
pub const P_PID: u64 = 1;
pub const P_PGID: u64 = 2;

/// The `wait4` pid selector for a `waitid` `idtype` and `id`. `P_ALL` selects any child, `P_PID`
/// one child, and `P_PGID` a group: group 0 is the caller's own group, and a positive `id` is the
/// group `-id` in the `wait4` convention.
///
/// # Errors
/// Returns `-EINVAL` for an unknown `idtype`, and `-ECHILD` for an id that no child can have.
pub fn waitid_selector(idtype: u64, id: u64) -> Result<i32, i64> {
    let number = i32::try_from(id).ok().filter(|&number| number > 0);
    match idtype {
        P_ALL => Ok(-1),
        P_PID => number.ok_or(-errno::ECHILD),
        P_PGID if id == 0 => Ok(0),
        P_PGID => number.map(|group| -group).ok_or(-errno::ECHILD),
        _ => Err(-errno::EINVAL),
    }
}

/// Whether `options` holds only the flags that `waitid` takes. Any other bit returns `-EINVAL`.
#[must_use]
pub const fn waitid_options_valid(options: u64) -> bool {
    const WAITID_FLAGS: u64 =
        proc::WNOHANG | proc::WSTOPPED | proc::WEXITED | proc::WCONTINUED | proc::WNOWAIT;
    options & !WAITID_FLAGS == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_and_continue_cancel_each_other_in_pending_mask() {
        let mut pending = 0u64;
        queue_signal_bits(&mut pending, signal::SIGTSTP);
        queue_signal_bits(&mut pending, signal::SIGSTOP);
        assert_ne!(pending & (1u64 << (signal::SIGTSTP - 1)), 0);
        assert_ne!(pending & (1u64 << (signal::SIGSTOP - 1)), 0);

        // SIGCONT clears all pending stop signals.
        queue_signal_bits(&mut pending, signal::SIGCONT);
        assert_eq!(pending & STOP_SIGNAL_MASK, 0);
        assert_ne!(pending & (1u64 << (signal::SIGCONT - 1)), 0);

        // A subsequent stop signal clears pending SIGCONT.
        queue_signal_bits(&mut pending, signal::SIGTTIN);
        assert_eq!(pending & (1u64 << (signal::SIGCONT - 1)), 0);
        assert_ne!(pending & (1u64 << (signal::SIGTTIN - 1)), 0);
    }

    #[test]
    fn wait_status_encodings_and_siginfo_decoding() {
        let stopped = encode_wait_stopped(signal::SIGTSTP);
        assert_eq!(stopped & 0xff, 0x7f);
        assert_eq!((stopped >> 8) & 0xff, 20);
        assert_eq!(wait_status_to_siginfo(stopped), (signal::CLD_STOPPED, 20));

        let continued = encode_wait_continued();
        assert_eq!(continued, 0xffff);
        assert_eq!(
            wait_status_to_siginfo(continued),
            (signal::CLD_CONTINUED, 18)
        );

        assert_eq!(wait_status_to_siginfo(42 << 8), (signal::CLD_EXITED, 42));
        assert_eq!(wait_status_to_siginfo(9), (signal::CLD_KILLED, 9));
    }

    #[test]
    fn wait_event_flags_validation() {
        assert_eq!(WaitEventFlags::from_waitid_options(0), Err(-errno::EINVAL));
        let flags =
            WaitEventFlags::from_waitid_options(proc::WSTOPPED | proc::WCONTINUED | proc::WNOWAIT)
                .unwrap();
        assert!(!flags.exited);
        assert!(flags.stopped);
        assert!(flags.continued);
        assert!(flags.nowait);
        assert!(!flags.wnohang);
    }

    #[test]
    fn orphan_pgrp_detection_follows_posix_session_parent_rule() {
        // Shell (pid 10, pgid 10, sid 10) -> Child (pid 20, pgid 20, sid 10) -> Grandchild (pid 21, pgid 20, sid 10)
        let alive_with_shell = [(10, 1, 10, 10), (20, 10, 20, 10), (21, 20, 20, 10)];
        assert!(!is_orphaned_pgrp(20, 10, &alive_with_shell));

        // Shell (10) exits; child (20) now has ppid 1 (sid 1 != 10), so pgid 20 is orphaned.
        let shell_exited = [(1, 0, 1, 1), (20, 1, 20, 10), (21, 20, 20, 10)];
        assert!(is_orphaned_pgrp(20, 10, &shell_exited));
    }
}

#[cfg(test)]
mod k21_tests {
    use super::*;
    use crate::abi::{errno, proc};

    #[test]
    fn waitid_selector_maps_each_idtype_to_a_wait4_pid() {
        assert_eq!(waitid_selector(P_ALL, 0), Ok(-1));
        assert_eq!(waitid_selector(P_ALL, 99), Ok(-1));
        assert_eq!(waitid_selector(P_PID, 42), Ok(42));
        assert_eq!(waitid_selector(P_PGID, 0), Ok(0));
        assert_eq!(waitid_selector(P_PGID, 7), Ok(-7));
    }

    #[test]
    fn waitid_selector_rejects_a_pid_no_child_can_have() {
        assert_eq!(waitid_selector(P_PID, 0), Err(-errno::ECHILD));
        assert_eq!(
            waitid_selector(P_PGID, u64::from(u32::MAX)),
            Err(-errno::ECHILD)
        );
    }

    #[test]
    fn waitid_selector_rejects_an_unknown_idtype() {
        assert_eq!(waitid_selector(3, 1), Err(-errno::EINVAL));
    }

    #[test]
    fn waitid_options_accept_only_the_waitid_flags() {
        assert!(waitid_options_valid(proc::WEXITED));
        assert!(waitid_options_valid(
            proc::WEXITED | proc::WNOHANG | proc::WNOWAIT
        ));
        assert!(waitid_options_valid(proc::WSTOPPED | proc::WCONTINUED));
        assert!(!waitid_options_valid(0x10));
        assert!(!waitid_options_valid(proc::WEXITED | 0x8000_0000));
    }
}
