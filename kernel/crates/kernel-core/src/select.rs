//! Pure `AArch64` Linux `pselect6` ABI, validation, fd-set bitset, timeout, and signal-mask helpers.

use crate::abi::{self, Timespec, errno, poll};

/// Maximum descriptor count supported by `fd_set` (`FD_SETSIZE = 1024`, matching `RLIMIT_NOFILE`).
pub const FD_SETSIZE: usize = 1024;
/// Number of 64-bit words in a `FD_SETSIZE` bitset.
pub const FD_SET_WORDS: usize = FD_SETSIZE / 64;
/// Size in bytes of the `AArch64` Linux kernel `sigset_t`.
pub const KERNEL_SIGSET_SIZE: u64 = 8;
/// Signals that cannot be blocked (`SIGKILL` = 9, `SIGSTOP` = 19).
pub const UNMASKABLE_SIGNALS: u64 = (1u64 << (abi::proc::SIGKILL - 1)) | (1u64 << 18);

/// Poll readiness bits that mark a descriptor readable in `select`/`pselect6`.
pub const SELECT_POLLIN_SET: i16 = poll::POLLIN | poll::POLLHUP | poll::POLLERR | poll::POLLNVAL;
/// Poll readiness bits that mark a descriptor writable in `select`/`pselect6`.
pub const SELECT_POLLOUT_SET: i16 = poll::POLLOUT | poll::POLLERR | poll::POLLNVAL;
/// Poll readiness bits that mark a descriptor exceptional in `select`/`pselect6`.
pub const SELECT_POLLEX_SET: i16 = poll::POLLPRI | poll::POLLNVAL;

const NSEC_PER_SEC: i64 = 1_000_000_000;

/// Linux `pselect6` sixth-argument structure (`struct { sigset_t *ss; size_t ss_len; }`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PselectSigmaskArg {
    pub ss_va: u64,
    pub ss_len: u64,
}

/// Normalized `pselect6` timeout state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectTimeout {
    /// `timeout == NULL`: wait indefinitely.
    Infinite,
    /// `timeout == { 0, 0 }`: non-blocking poll; do not write back remaining time.
    Zero,
    /// `timeout > 0`: monotonic deadline in nanoseconds.
    Deadline(u64),
}

/// Kernel-side representation of `fd_set` inputs or outputs up to `FD_SETSIZE`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SelectSets {
    pub read: [u64; FD_SET_WORDS],
    pub write: [u64; FD_SET_WORDS],
    pub except: [u64; FD_SET_WORDS],
}

/// Validate `nfds` (`0 <= nfds <= FD_SETSIZE`), treating the `AArch64` register as signed `c_int`.
///
/// # Errors
/// Returns `-EINVAL` when `nfds < 0` or `nfds > FD_SETSIZE`.
pub fn validate_nfds(nfds_raw: u64) -> Result<usize, i64> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux pselect6 nfds argument is a 32-bit signed int"
    )]
    let nfds_i32 = nfds_raw as i32;
    if nfds_i32 < 0 {
        return Err(-errno::EINVAL);
    }
    let nfds = usize::try_from(nfds_i32).map_err(|_| -errno::EINVAL)?;
    if nfds > FD_SETSIZE {
        return Err(-errno::EINVAL);
    }
    Ok(nfds)
}

/// Number of 64-bit `unsigned long` words needed to hold `nfds` descriptor bits.
#[must_use]
pub const fn fd_set_words(nfds: usize) -> usize {
    nfds.div_ceil(64)
}

/// Number of bytes needed to hold `nfds` descriptor bits (rounded up to `u64` words).
#[must_use]
pub const fn fd_set_bytes(nfds: usize) -> usize {
    fd_set_words(nfds) * 8
}

/// Bitmask of valid bits in the final active `u64` word for `nfds`.
#[must_use]
pub const fn last_word_mask(nfds: usize) -> u64 {
    if nfds == 0 {
        0
    } else if nfds.is_multiple_of(64) {
        u64::MAX
    } else {
        (1u64 << (nfds % 64)) - 1
    }
}

/// Validate the sixth-argument `PselectSigmaskArg`.
///
/// Returns `Ok(true)` when a non-null `ss_va` must be copied from user space, or `Ok(false)` when
/// `ss_va == 0` (matching Linux `set_user_sigmask`, which ignores `ss_len` when `ss_va` is NULL).
///
/// # Errors
/// Returns `-EINVAL` when `ss_va != 0` and `ss_len != KERNEL_SIGSET_SIZE`.
pub const fn validate_sigmask_arg(arg: PselectSigmaskArg) -> Result<bool, i64> {
    if arg.ss_va == 0 {
        return Ok(false);
    }
    if arg.ss_len != KERNEL_SIGSET_SIZE {
        return Err(-errno::EINVAL);
    }
    Ok(true)
}

/// Validate and convert a user `Timespec` into a [`SelectTimeout`] relative to `now_ns`.
///
/// # Errors
/// Returns `-EINVAL` if `tv_sec < 0`, `tv_nsec < 0`, or `tv_nsec >= 1_000_000_000`.
pub const fn parse_timeout(ts: Timespec, now_ns: u64) -> Result<SelectTimeout, i64> {
    if ts.tv_sec < 0 || ts.tv_nsec < 0 || ts.tv_nsec >= NSEC_PER_SEC {
        return Err(-errno::EINVAL);
    }
    if ts.tv_sec == 0 && ts.tv_nsec == 0 {
        return Ok(SelectTimeout::Zero);
    }
    let dur_ns = ts
        .tv_sec
        .cast_unsigned()
        .saturating_mul(NSEC_PER_SEC.cast_unsigned())
        .saturating_add(ts.tv_nsec.cast_unsigned());
    Ok(SelectTimeout::Deadline(now_ns.saturating_add(dur_ns)))
}

/// Compute the remaining timeout to write back to userspace, or `None` if no writeback applies.
///
/// Matches Linux `poll_select_finish`: `Infinite` and `Zero` timeouts are not updated.
#[must_use]
pub const fn remaining_timeout(timeout: SelectTimeout, now_ns: u64) -> Option<Timespec> {
    match timeout {
        SelectTimeout::Infinite | SelectTimeout::Zero => None,
        SelectTimeout::Deadline(end_ns) => {
            let rem_ns = end_ns.saturating_sub(now_ns);
            let nsec_u64 = NSEC_PER_SEC.cast_unsigned();
            Some(Timespec {
                tv_sec: (rem_ns / nsec_u64).cast_signed(),
                tv_nsec: (rem_ns % nsec_u64).cast_signed(),
            })
        }
    }
}

/// Decode `fd_set_bytes(nfds)` little-endian bytes into a fixed `FD_SET_WORDS` array, masking out
/// bits `>= nfds` in the final active word.
#[must_use]
pub fn decode_fd_set(bytes: &[u8], nfds: usize) -> [u64; FD_SET_WORDS] {
    let mut words = [0u64; FD_SET_WORDS];
    let nwords = fd_set_words(nfds).min(FD_SET_WORDS);
    for (idx, word) in words.iter_mut().take(nwords).enumerate() {
        let start = idx * 8;
        if let Some(chunk) = bytes.get(start..start + 8)
            && let Ok(arr) = <[u8; 8]>::try_from(chunk)
        {
            *word = u64::from_le_bytes(arr);
        }
    }
    if nwords > 0 {
        words[nwords - 1] &= last_word_mask(nfds);
    }
    words
}

/// Encode `fd_set_words(nfds)` words into `out` (`fd_set_bytes(nfds)` bytes), masking bits `>= nfds`
/// in the final active word.
pub fn encode_fd_set(words: &[u64; FD_SET_WORDS], nfds: usize, out: &mut [u8]) {
    let nwords = fd_set_words(nfds).min(FD_SET_WORDS);
    for (idx, &w) in words.iter().take(nwords).enumerate() {
        let masked = if idx + 1 == nwords {
            w & last_word_mask(nfds)
        } else {
            w
        };
        let start = idx * 8;
        if let Some(dst) = out.get_mut(start..start + 8) {
            dst.copy_from_slice(&masked.to_le_bytes());
        }
    }
}

/// Map `select` read/write/except interest bits for one FD into `poll` `events`.
#[must_use]
pub const fn poll_request_mask(want_read: bool, want_write: bool, want_except: bool) -> i16 {
    let mut mask = 0i16;
    if want_read {
        mask |= poll::POLLIN;
    }
    if want_write {
        mask |= poll::POLLOUT;
    }
    if want_except {
        mask |= poll::POLLPRI;
    }
    mask
}

/// Prevalidate that every descriptor in `0..nfds` selected in `input` is open, returning
/// `-EBADF` on the first closed descriptor before any readiness polling runs (matching Linux
/// `max_select_fd`).
///
/// # Errors
/// Returns `-EBADF` if any selected descriptor is not open.
pub fn validate_open_fds<F>(nfds: usize, input: &SelectSets, mut is_open: F) -> Result<(), i64>
where
    F: FnMut(i32) -> bool,
{
    let nwords = fd_set_words(nfds).min(FD_SET_WORDS);
    let tail_mask = last_word_mask(nfds);

    for word_idx in 0..nwords {
        let word_mask = if word_idx + 1 == nwords {
            tail_mask
        } else {
            u64::MAX
        };
        let mut union_w =
            (input.read[word_idx] | input.write[word_idx] | input.except[word_idx]) & word_mask;
        while union_w != 0 {
            let bit_idx = union_w.trailing_zeros() as usize;
            union_w &= !(1u64 << bit_idx);
            let fd = i32::try_from(word_idx * 64 + bit_idx).map_err(|_| -errno::EBADF)?;
            if !is_open(fd) {
                return Err(-errno::EBADF);
            }
        }
    }
    Ok(())
}

/// Evaluate all descriptors in `0..nfds` present in `input` using `poll_fd(fd, events)`.
///
/// `poll_fd` returns `Some(revents)` for an open FD or `None` if an FD was closed concurrently
/// after [`validate_open_fds`] (reported as `POLLNVAL`).
///
/// Returns `(ready_bit_count, output_sets)` where each ready `(fd, set)` pair increments the count
/// independently.
///
/// # Errors
/// Returns `-EBADF` if a bit index overflows `i32`.
pub fn evaluate_sets<F>(
    nfds: usize,
    input: &SelectSets,
    mut poll_fd: F,
) -> Result<(usize, SelectSets), i64>
where
    F: FnMut(i32, i16) -> Option<i16>,
{
    let mut out = SelectSets::default();
    let mut count = 0usize;
    let nwords = fd_set_words(nfds).min(FD_SET_WORDS);
    let tail_mask = last_word_mask(nfds);

    for word_idx in 0..nwords {
        let word_mask = if word_idx + 1 == nwords {
            tail_mask
        } else {
            u64::MAX
        };
        let in_w = input.read[word_idx] & word_mask;
        let out_w = input.write[word_idx] & word_mask;
        let ex_w = input.except[word_idx] & word_mask;
        let mut union_w = in_w | out_w | ex_w;

        while union_w != 0 {
            let bit_idx = union_w.trailing_zeros() as usize;
            let bit = 1u64 << bit_idx;
            union_w &= !bit;

            let fd = i32::try_from(word_idx * 64 + bit_idx).map_err(|_| -errno::EBADF)?;
            let want_read = (in_w & bit) != 0;
            let want_write = (out_w & bit) != 0;
            let want_except = (ex_w & bit) != 0;
            let req = poll_request_mask(want_read, want_write, want_except);

            let revents = poll_fd(fd, req).unwrap_or(poll::POLLNVAL);

            if want_read && (revents & SELECT_POLLIN_SET) != 0 {
                out.read[word_idx] |= bit;
                count += 1;
            }
            if want_write && (revents & SELECT_POLLOUT_SET) != 0 {
                out.write[word_idx] |= bit;
                count += 1;
            }
            if want_except && (revents & SELECT_POLLEX_SET) != 0 {
                out.except[word_idx] |= bit;
                count += 1;
            }
        }
    }

    Ok((count, out))
}

/// Atomically install a temporary signal mask, preserving the previous mask in `saved_sigmask`.
///
/// # Panics
/// Panics if `saved_sigmask` already holds an unconsumed mask.
pub fn install_temporary_sigmask(
    sig_mask: &mut u64,
    saved_sigmask: &mut Option<u64>,
    temp_mask: u64,
) {
    assert!(
        saved_sigmask.is_none(),
        "temporary sigmask installed while saved_sigmask is still occupied"
    );
    *saved_sigmask = Some(*sig_mask & !UNMASKABLE_SIGNALS);
    *sig_mask = temp_mask & !UNMASKABLE_SIGNALS;
}

/// Restore `saved_sigmask` if one is still pending restoration (e.g. normal `pselect6` return or
/// `EINTR` with no deliverable handler).
pub fn restore_saved_sigmask(sig_mask: &mut u64, saved_sigmask: &mut Option<u64>) {
    if let Some(saved) = saved_sigmask.take() {
        *sig_mask = saved & !UNMASKABLE_SIGNALS;
    }
}

/// Compute the mask saved into `UserSignalFrame` and update `sig_mask` for handler entry.
///
/// If a temporary mask was active (`saved_sigmask.is_some()`), the signal frame records the
/// original pre-`pselect6` mask (consuming `saved_sigmask`), while `sig_mask` during the handler
/// is built from the current (temporary) mask unioned with `act_mask` and `sig` (unless
/// `sa_nodefer`). `rt_sigreturn` then restores the original mask from the frame.
pub fn deliver_handler_sigmask(
    sig_mask: &mut u64,
    saved_sigmask: &mut Option<u64>,
    sig: u32,
    act_mask: u64,
    sa_nodefer: bool,
) -> u64 {
    let frame_saved = saved_sigmask.take().unwrap_or(*sig_mask) & !UNMASKABLE_SIGNALS;
    let mut handler_mask = *sig_mask | act_mask;
    if !sa_nodefer && (1..=64).contains(&sig) {
        handler_mask |= 1u64 << (sig - 1);
    }
    *sig_mask = handler_mask & !UNMASKABLE_SIGNALS;
    frame_saved
}

/// Sanitize a signal mask read from a `UserSignalFrame` on `rt_sigreturn`.
#[must_use]
pub const fn sanitize_sigreturn_mask(frame_saved_mask: u64) -> u64 {
    frame_saved_mask & !UNMASKABLE_SIGNALS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sigmask_arg_layout() {
        assert_eq!(core::mem::size_of::<PselectSigmaskArg>(), 16);
        assert_eq!(core::mem::align_of::<PselectSigmaskArg>(), 8);
    }

    #[test]
    fn validate_nfds_bounds() {
        assert_eq!(validate_nfds(u64::MAX), Err(-errno::EINVAL)); // -1
        assert_eq!(
            validate_nfds(i64::from(i32::MIN).cast_unsigned()),
            Err(-errno::EINVAL)
        );
        assert_eq!(validate_nfds(0), Ok(0));
        assert_eq!(validate_nfds(1), Ok(1));
        assert_eq!(validate_nfds(64), Ok(64));
        assert_eq!(validate_nfds(1024), Ok(1024));
        assert_eq!(validate_nfds(1025), Err(-errno::EINVAL));
        assert_eq!(validate_nfds(i32::MAX as u64), Err(-errno::EINVAL));
    }

    #[test]
    fn fd_set_sizing_and_tail_masking() {
        assert_eq!(fd_set_words(0), 0);
        assert_eq!(fd_set_bytes(0), 0);
        assert_eq!(fd_set_words(1), 1);
        assert_eq!(fd_set_bytes(1), 8);
        assert_eq!(fd_set_words(64), 1);
        assert_eq!(fd_set_words(65), 2);
        assert_eq!(fd_set_bytes(65), 16);
        assert_eq!(fd_set_words(1024), 16);
        assert_eq!(fd_set_bytes(1024), 128);

        assert_eq!(last_word_mask(0), 0);
        assert_eq!(last_word_mask(1), 1);
        assert_eq!(last_word_mask(64), u64::MAX);
        assert_eq!(last_word_mask(65), 1);

        let raw = [0xffu8; 16];
        let decoded = decode_fd_set(&raw, 66);
        assert_eq!(decoded[0], u64::MAX);
        assert_eq!(decoded[1], 0b11);
        assert_eq!(decoded[2], 0);

        let mut encoded = [0u8; 16];
        encode_fd_set(&decoded, 66, &mut encoded);
        assert_eq!(&encoded[0..8], &u64::MAX.to_le_bytes());
        assert_eq!(&encoded[8..16], &0b11u64.to_le_bytes());
    }

    #[test]
    fn validate_sigmask_arg_cases() {
        assert_eq!(
            validate_sigmask_arg(PselectSigmaskArg {
                ss_va: 0,
                ss_len: 1234
            }),
            Ok(false)
        );
        assert_eq!(
            validate_sigmask_arg(PselectSigmaskArg {
                ss_va: 0x1000,
                ss_len: 8
            }),
            Ok(true)
        );
        for bad_len in [0, 4, 7, 9, 16] {
            assert_eq!(
                validate_sigmask_arg(PselectSigmaskArg {
                    ss_va: 0x1000,
                    ss_len: bad_len
                }),
                Err(-errno::EINVAL)
            );
        }
    }

    #[test]
    fn timeout_parsing_and_remaining_writeback() {
        assert_eq!(
            parse_timeout(
                Timespec {
                    tv_sec: -1,
                    tv_nsec: 0
                },
                1000
            ),
            Err(-errno::EINVAL)
        );
        assert_eq!(
            parse_timeout(
                Timespec {
                    tv_sec: 0,
                    tv_nsec: -1
                },
                1000
            ),
            Err(-errno::EINVAL)
        );
        assert_eq!(
            parse_timeout(
                Timespec {
                    tv_sec: 0,
                    tv_nsec: 1_000_000_000
                },
                1000
            ),
            Err(-errno::EINVAL)
        );

        let zero = parse_timeout(
            Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            500,
        )
        .unwrap();
        assert_eq!(zero, SelectTimeout::Zero);
        assert!(remaining_timeout(zero, 600).is_none());
        assert!(remaining_timeout(SelectTimeout::Infinite, 600).is_none());

        let dl = parse_timeout(
            Timespec {
                tv_sec: 1,
                tv_nsec: 250_000_000,
            },
            100_000_000,
        )
        .unwrap();
        assert_eq!(dl, SelectTimeout::Deadline(1_350_000_000));
        let rem = remaining_timeout(dl, 600_000_000).unwrap();
        assert_eq!(rem.tv_sec, 0);
        assert_eq!(rem.tv_nsec, 750_000_000);

        let expired = remaining_timeout(dl, 2_000_000_000).unwrap();
        assert_eq!(expired.tv_sec, 0);
        assert_eq!(expired.tv_nsec, 0);
    }

    #[test]
    fn evaluate_sets_counts_multi_set_high_fds_and_ebadf() {
        let mut input = SelectSets::default();
        // fd 3 in read + write + except, fd 700 in read, fd 1023 in write.
        input.read[0] |= 1 << 3;
        input.write[0] |= 1 << 3;
        input.except[0] |= 1 << 3;
        input.read[700 / 64] |= 1 << (700 % 64);
        input.write[1023 / 64] |= 1 << (1023 % 64);
        // Set bit 1023 must be ignored when nfds == 1023.
        assert_eq!(
            validate_open_fds(1023, &input, |fd| matches!(fd, 3 | 700)),
            Ok(())
        );
        let (cnt, out) = evaluate_sets(1023, &input, |fd, _req| match fd {
            3 => Some(poll::POLLIN | poll::POLLOUT | poll::POLLPRI),
            700 => Some(poll::POLLHUP),
            1023 => panic!("fd >= nfds must not be polled"),
            _ => None,
        })
        .unwrap();
        assert_eq!(cnt, 4);
        assert_ne!(out.read[0] & (1 << 3), 0);
        assert_ne!(out.write[0] & (1 << 3), 0);
        assert_ne!(out.except[0] & (1 << 3), 0);
        assert_ne!(out.read[700 / 64] & (1 << (700 % 64)), 0);
        assert_eq!(out.write[1023 / 64] & (1 << (1023 % 64)), 0);

        // Full FD_SETSIZE = 1024 includes fd 1023.
        let (cnt_full, out_full) = evaluate_sets(1024, &input, |fd, _req| match fd {
            3 => Some(poll::POLLERR), // POLLERR marks both read and write, not except.
            700 => Some(0),
            1023 => Some(poll::POLLOUT),
            _ => None,
        })
        .unwrap();
        assert_eq!(cnt_full, 3);
        assert_ne!(out_full.read[0] & (1 << 3), 0);
        assert_ne!(out_full.write[0] & (1 << 3), 0);
        assert_eq!(out_full.except[0] & (1 << 3), 0);
        assert_eq!(out_full.read[700 / 64] & (1 << (700 % 64)), 0);
        assert_ne!(out_full.write[1023 / 64] & (1 << (1023 % 64)), 0);

        // Closed fd 700 must yield EBADF in prevalidation before any polling occurs.
        let err = validate_open_fds(1024, &input, |fd| matches!(fd, 3 | 1023));
        assert_eq!(err, Err(-errno::EBADF));

        // Concurrent close after prevalidation yields POLLNVAL.
        let (cnt_nval, out_nval) = evaluate_sets(1024, &input, |fd, _req| match fd {
            700 => None,
            _ => Some(0),
        })
        .unwrap();
        assert_eq!(cnt_nval, 1);
        assert_ne!(out_nval.read[700 / 64] & (1 << (700 % 64)), 0);
    }

    #[test]
    #[should_panic(expected = "saved_sigmask is still occupied")]
    fn double_install_temporary_sigmask_panics() {
        let mut sig_mask = 0u64;
        let mut saved_sigmask = None;
        install_temporary_sigmask(&mut sig_mask, &mut saved_sigmask, 1);
        install_temporary_sigmask(&mut sig_mask, &mut saved_sigmask, 2);
    }

    #[test]
    fn atomic_temp_sigmask_state_machine() {
        let sigusr1 = 10u32;
        let sigusr2 = 12u32;
        let orig_mask = (1u64 << (sigusr1 - 1)) | (1u64 << (sigusr2 - 1));
        let mut sig_mask = orig_mask;
        let mut saved_sigmask = None;

        // 1. Install temporary mask unblocking SIGUSR1 while keeping SIGUSR2 blocked.
        // Also attempt to block SIGKILL/SIGSTOP: must be stripped.
        let temp_mask = (1u64 << (sigusr2 - 1)) | UNMASKABLE_SIGNALS;
        install_temporary_sigmask(&mut sig_mask, &mut saved_sigmask, temp_mask);
        assert_eq!(sig_mask, 1u64 << (sigusr2 - 1));
        assert_eq!(saved_sigmask, Some(orig_mask));

        // 2. Deliver newly unblocked SIGUSR1 (SA_NODEFER = false, sa_mask = 0).
        let frame_saved =
            deliver_handler_sigmask(&mut sig_mask, &mut saved_sigmask, sigusr1, 0, false);
        assert_eq!(frame_saved, orig_mask);
        assert_eq!(saved_sigmask, None);
        // Inside handler: temp_mask | SIGUSR1.
        assert_eq!(sig_mask, (1u64 << (sigusr2 - 1)) | (1u64 << (sigusr1 - 1)));

        // 3. sigreturn restores the original pre-pselect6 mask.
        sig_mask = sanitize_sigreturn_mask(frame_saved | UNMASKABLE_SIGNALS);
        assert_eq!(sig_mask, orig_mask);

        // 4. Non-EINTR return restores original mask directly.
        install_temporary_sigmask(&mut sig_mask, &mut saved_sigmask, 0);
        assert_eq!(sig_mask, 0);
        restore_saved_sigmask(&mut sig_mask, &mut saved_sigmask);
        assert_eq!(sig_mask, orig_mask);
        assert_eq!(saved_sigmask, None);
    }

    #[test]
    fn restoring_saved_sigmask_unblocks_pending_signal_for_reevaluation() {
        let sigusr1_bit = 1u64 << 9;
        let sigusr2_bit = 1u64 << 11;
        // Original mask allows SIGUSR2, blocks SIGUSR1; temp mask blocks SIGUSR2 too.
        let mut sig_mask = sigusr1_bit;
        let mut saved_sigmask = None;
        install_temporary_sigmask(&mut sig_mask, &mut saved_sigmask, sigusr1_bit | sigusr2_bit);
        let pending = sigusr2_bit;
        assert_eq!(pending & !sig_mask, 0);

        restore_saved_sigmask(&mut sig_mask, &mut saved_sigmask);
        assert_eq!(sig_mask, sigusr1_bit);
        assert_eq!(saved_sigmask, None);
        assert_eq!(pending & !sig_mask, sigusr2_bit);
    }
}
