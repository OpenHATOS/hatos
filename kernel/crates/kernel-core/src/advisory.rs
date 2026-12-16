//! Advisory and memory-ordering system calls (contract K10 in
//! `specs/001-firefox-on-hatos/contracts/kernel-abi.md`).
//!
//! This module is pure logic. `readahead(2)` may do no prefetching, because the call is
//! advisory, but it must report the same errors as Linux. `membarrier(2)` answers QUERY with
//! the commands HATOS implements, and keeps the registration that the expedited commands
//! need. The x86-64 glue in `hatos-kernel/src/x86_64/user.rs` reads and stores the
//! registration, executes the fence when [`Outcome::fence`] is set, and returns the value.

use crate::abi::{errno, file_mode};

/// `MEMBARRIER_CMD_QUERY`: returns the mask of commands the kernel supports.
pub const MEMBARRIER_CMD_QUERY: u64 = 0;
/// `MEMBARRIER_CMD_GLOBAL`: a full barrier for every thread of every process.
pub const MEMBARRIER_CMD_GLOBAL: u64 = 1 << 0;
/// `MEMBARRIER_CMD_GLOBAL_EXPEDITED`: as `GLOBAL`, for processes that registered.
pub const MEMBARRIER_CMD_GLOBAL_EXPEDITED: u64 = 1 << 1;
/// `MEMBARRIER_CMD_REGISTER_GLOBAL_EXPEDITED`: allows `GLOBAL_EXPEDITED` in this process.
pub const MEMBARRIER_CMD_REGISTER_GLOBAL_EXPEDITED: u64 = 1 << 2;
/// `MEMBARRIER_CMD_PRIVATE_EXPEDITED`: a full barrier for the threads of this process.
pub const MEMBARRIER_CMD_PRIVATE_EXPEDITED: u64 = 1 << 3;
/// `MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED`: allows `PRIVATE_EXPEDITED` in this process.
pub const MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED: u64 = 1 << 4;
/// The commands HATOS implements. This is the mask that `QUERY` returns. The sync-core and
/// rseq commands are not implemented, so they return `EINVAL`.
pub const MEMBARRIER_SUPPORTED: u64 = MEMBARRIER_CMD_GLOBAL
    | MEMBARRIER_CMD_GLOBAL_EXPEDITED
    | MEMBARRIER_CMD_REGISTER_GLOBAL_EXPEDITED
    | MEMBARRIER_CMD_PRIVATE_EXPEDITED
    | MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED;

/// Which expedited commands a process has registered for. A fork copies it, and an exec
/// clears it, as on Linux.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Registration {
    global: bool,
    private: bool,
}

impl Registration {
    /// No expedited command is registered: the state of a new program image.
    pub const NONE: Self = Self {
        global: false,
        private: false,
    };
}

/// What a `membarrier` call returns and does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The value the system call returns.
    pub value: i64,
    /// The registration after the call.
    pub registration: Registration,
    /// Whether the caller must execute a full memory fence before it returns.
    pub fence: bool,
}

/// True when the expedited `command` was registered by this process.
fn expedited_registered(command: u64, registration: Registration) -> bool {
    if command == MEMBARRIER_CMD_GLOBAL_EXPEDITED {
        registration.global
    } else {
        registration.private
    }
}

/// The rule for one `membarrier(command, flags)` call made by a process with `registration`.
///
/// # Errors
/// - `EINVAL` for a flag (none is defined here) and for a command outside
///   [`MEMBARRIER_SUPPORTED`].
/// - `EPERM` for an expedited command before its registration (Linux).
pub fn membarrier(command: u64, flags: u64, registration: Registration) -> Result<Outcome, i64> {
    if flags != 0 {
        return Err(-errno::EINVAL);
    }
    let keep = |fence| Outcome {
        value: 0,
        registration,
        fence,
    };
    match command {
        MEMBARRIER_CMD_QUERY => Ok(Outcome {
            value: i64::try_from(MEMBARRIER_SUPPORTED).unwrap_or(0),
            registration,
            fence: false,
        }),
        MEMBARRIER_CMD_GLOBAL => Ok(keep(true)),
        MEMBARRIER_CMD_GLOBAL_EXPEDITED | MEMBARRIER_CMD_PRIVATE_EXPEDITED
            if expedited_registered(command, registration) =>
        {
            Ok(keep(true))
        }
        MEMBARRIER_CMD_GLOBAL_EXPEDITED | MEMBARRIER_CMD_PRIVATE_EXPEDITED => Err(-errno::EPERM),
        MEMBARRIER_CMD_REGISTER_GLOBAL_EXPEDITED => Ok(Outcome {
            value: 0,
            registration: Registration {
                global: true,
                ..registration
            },
            fence: false,
        }),
        MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED => Ok(Outcome {
            value: 0,
            registration: Registration {
                private: true,
                ..registration
            },
            fence: false,
        }),
        _ => Err(-errno::EINVAL),
    }
}

/// The result of `readahead(fd, offset, count)`, given what `fstat` found for `fd`.
///
/// `file` is the error from looking up the descriptor (`EBADF` for one that is not open), or
/// the file's `st_mode`. Only a regular file can be read ahead. Other files return `EINVAL`,
/// as on Linux. A regular file returns 0, and nothing is prefetched.
///
/// # Errors
/// Passes the lookup error through, and returns `EINVAL` for a file that is not regular.
pub fn readahead_result(file: Result<u32, i64>) -> Result<i64, i64> {
    match file? {
        mode if mode & file_mode::S_IFMT == file_mode::S_IFREG => Ok(0),
        _ => Err(-errno::EINVAL),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Registration = Registration {
        global: false,
        private: false,
    };

    #[test]
    fn query_returns_the_supported_mask_and_changes_nothing() {
        let outcome = membarrier(MEMBARRIER_CMD_QUERY, 0, NONE).unwrap();
        assert_eq!(outcome.value, 31);
        assert_eq!(outcome.registration, NONE);
        assert!(!outcome.fence);
    }

    #[test]
    fn the_supported_mask_is_the_five_implemented_commands() {
        assert_eq!(MEMBARRIER_SUPPORTED, 0x1f);
    }

    #[test]
    fn global_is_always_allowed_and_fences() {
        let outcome = membarrier(MEMBARRIER_CMD_GLOBAL, 0, NONE).unwrap();
        assert_eq!(outcome.value, 0);
        assert!(outcome.fence);
    }

    #[test]
    fn expedited_commands_need_their_registration_first() {
        assert_eq!(
            membarrier(MEMBARRIER_CMD_PRIVATE_EXPEDITED, 0, NONE),
            Err(-errno::EPERM)
        );
        assert_eq!(
            membarrier(MEMBARRIER_CMD_GLOBAL_EXPEDITED, 0, NONE),
            Err(-errno::EPERM)
        );
    }

    #[test]
    fn registering_private_allows_only_the_private_command() {
        let registered = membarrier(MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED, 0, NONE).unwrap();
        assert_eq!(registered.value, 0);
        assert!(!registered.fence);
        let private =
            membarrier(MEMBARRIER_CMD_PRIVATE_EXPEDITED, 0, registered.registration).unwrap();
        assert_eq!(private.value, 0);
        assert!(private.fence);
        assert_eq!(
            membarrier(MEMBARRIER_CMD_GLOBAL_EXPEDITED, 0, registered.registration),
            Err(-errno::EPERM)
        );
    }

    #[test]
    fn registering_global_allows_only_the_global_expedited_command() {
        let registered = membarrier(MEMBARRIER_CMD_REGISTER_GLOBAL_EXPEDITED, 0, NONE).unwrap();
        let expedited =
            membarrier(MEMBARRIER_CMD_GLOBAL_EXPEDITED, 0, registered.registration).unwrap();
        assert!(expedited.fence);
        assert_eq!(
            membarrier(MEMBARRIER_CMD_PRIVATE_EXPEDITED, 0, registered.registration),
            Err(-errno::EPERM)
        );
    }

    #[test]
    fn commands_outside_the_mask_and_any_flag_are_einval() {
        // SYNC_CORE, RSEQ and an undefined bit are not implemented.
        for command in [1 << 5, 1 << 6, 1 << 7, 1 << 8, 0x1_0000] {
            assert_eq!(
                membarrier(command, 0, NONE),
                Err(-errno::EINVAL),
                "command {command:#x}"
            );
        }
        assert_eq!(
            membarrier(MEMBARRIER_CMD_QUERY, 1, NONE),
            Err(-errno::EINVAL)
        );
        assert_eq!(
            membarrier(MEMBARRIER_CMD_GLOBAL, 1, NONE),
            Err(-errno::EINVAL)
        );
    }

    #[test]
    fn readahead_of_a_regular_file_returns_zero() {
        assert_eq!(readahead_result(Ok(file_mode::S_IFREG | 0o644)), Ok(0));
    }

    #[test]
    fn readahead_of_a_descriptor_that_is_not_open_is_ebadf() {
        assert_eq!(readahead_result(Err(-errno::EBADF)), Err(-errno::EBADF));
    }

    #[test]
    fn readahead_of_a_pipe_or_directory_is_einval() {
        assert_eq!(
            readahead_result(Ok(file_mode::S_IFIFO | 0o600)),
            Err(-errno::EINVAL)
        );
        assert_eq!(readahead_result(Ok(0o040_755)), Err(-errno::EINVAL));
    }
}
