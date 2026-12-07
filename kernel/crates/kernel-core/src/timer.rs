//! Pure-Rust POSIX interval timers (`setitimer`/`getitimer`), POSIX timers
//! (`timer_create`/`timer_settime`/`timer_gettime`/`timer_getoverrun`/`timer_delete`),
//! and `clock_getres` resolution helpers.

use crate::abi::{
    ITimerSpec, ITimerVal, SigEvent, Timespec, Timeval, clock_id, errno, itimer, sigev, signal,
};

/// Maximum POSIX timers per process.
pub const MAX_POSIX_TIMERS: usize = 32;
/// Coarse tick resolution in nanoseconds (100 Hz = 10 ms).
pub const COARSE_RES_NS: u64 = 10_000_000;

/// Compute timer resolution in nanoseconds for `clock_getres`.
///
/// # Errors
/// Returns `-EINVAL` for unsupported clock IDs.
pub const fn clock_resolution_ns(clock: u64, counter_freq_hz: u64) -> Result<u64, i64> {
    match clock {
        clock_id::CLOCK_REALTIME
        | clock_id::CLOCK_MONOTONIC
        | clock_id::CLOCK_PROCESS_CPUTIME_ID
        | clock_id::CLOCK_THREAD_CPUTIME_ID
        | clock_id::CLOCK_MONOTONIC_RAW
        | clock_id::CLOCK_BOOTTIME => {
            let hz = if counter_freq_hz == 0 {
                1
            } else {
                counter_freq_hz
            };
            let res = 1_000_000_000 / hz;
            Ok(if res == 0 { 1 } else { res })
        }
        clock_id::CLOCK_REALTIME_COARSE | clock_id::CLOCK_MONOTONIC_COARSE => Ok(COARSE_RES_NS),
        _ => Err(-errno::EINVAL),
    }
}

/// Validate and convert a `Timeval` to nanoseconds.
///
/// # Errors
/// Returns `-EINVAL` if `tv_sec < 0` or `tv_usec` is outside `0..1_000_000`.
pub const fn timeval_to_ns(tv: Timeval) -> Result<u64, i64> {
    if tv.tv_sec < 0 || tv.tv_usec < 0 || tv.tv_usec >= 1_000_000 {
        return Err(-errno::EINVAL);
    }
    Ok(tv
        .tv_sec
        .cast_unsigned()
        .saturating_mul(1_000_000_000)
        .saturating_add(tv.tv_usec.cast_unsigned().saturating_mul(1_000)))
}

/// Convert nanoseconds to `Timeval`.
#[must_use]
pub const fn ns_to_timeval(ns: u64) -> Timeval {
    Timeval {
        tv_sec: (ns / 1_000_000_000).cast_signed(),
        tv_usec: ((ns % 1_000_000_000) / 1_000).cast_signed(),
    }
}

/// Validate and convert a `Timespec` to nanoseconds.
///
/// # Errors
/// Returns `-EINVAL` if `tv_sec < 0` or `tv_nsec` is outside `0..1_000_000_000`.
pub const fn timespec_to_ns(ts: Timespec) -> Result<u64, i64> {
    if ts.tv_sec < 0 || ts.tv_nsec < 0 || ts.tv_nsec >= 1_000_000_000 {
        return Err(-errno::EINVAL);
    }
    Ok(ts
        .tv_sec
        .cast_unsigned()
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec.cast_unsigned()))
}

/// Convert nanoseconds to `Timespec`.
#[must_use]
pub const fn ns_to_timespec(ns: u64) -> Timespec {
    Timespec {
        tv_sec: (ns / 1_000_000_000).cast_signed(),
        tv_nsec: (ns % 1_000_000_000).cast_signed(),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ItimerSlot {
    armed: bool,
    deadline_ns: u64,
    interval_ns: u64,
}

/// Per-process POSIX interval timers (`ITIMER_REAL`, `ITIMER_VIRTUAL`, `ITIMER_PROF`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ItimerState {
    slots: [ItimerSlot; 3],
}

impl ItimerState {
    /// Snapshot remaining time and interval for `which` at `now_ns`.
    ///
    /// # Errors
    /// Returns `-EINVAL` if `which > ITIMER_PROF`.
    pub const fn get(&self, which: usize, now_ns: u64) -> Result<ITimerVal, i64> {
        if which > itimer::ITIMER_PROF {
            return Err(-errno::EINVAL);
        }
        let slot = self.slots[which];
        let rem = if slot.armed {
            slot.deadline_ns.saturating_sub(now_ns)
        } else {
            0
        };
        Ok(ITimerVal {
            it_interval: ns_to_timeval(slot.interval_ns),
            it_value: ns_to_timeval(rem),
        })
    }

    /// Arm or disarm `which` at `now_ns`, returning the previous `ITimerVal`.
    ///
    /// # Errors
    /// Returns `-EINVAL` for invalid `which` or malformed `Timeval`.
    pub fn set(&mut self, which: usize, new_val: ITimerVal, now_ns: u64) -> Result<ITimerVal, i64> {
        let prev = self.get(which, now_ns)?;
        let value_ns = timeval_to_ns(new_val.it_value)?;
        let interval_ns = timeval_to_ns(new_val.it_interval)?;
        self.slots[which] = if value_ns == 0 {
            ItimerSlot {
                armed: false,
                deadline_ns: 0,
                interval_ns: 0,
            }
        } else {
            ItimerSlot {
                armed: true,
                deadline_ns: now_ns.saturating_add(value_ns),
                interval_ns,
            }
        };
        Ok(prev)
    }

    /// Poll all three interval timers against `(mono_ns, user_ns, prof_ns)` and return
    /// the array of expired signals (`Some(SIGALRM)`, `Some(SIGVTALRM)`, `Some(SIGPROF)`).
    pub const fn poll_expired(
        &mut self,
        mono_ns: u64,
        user_ns: u64,
        prof_ns: u64,
    ) -> [Option<u32>; 3] {
        let nows = [mono_ns, user_ns, prof_ns];
        let sigs = [signal::SIGALRM, signal::SIGVTALRM, signal::SIGPROF];
        let mut fired = [None, None, None];
        let mut i = 0;
        while i < 3 {
            let slot = &mut self.slots[i];
            if slot.armed && nows[i] >= slot.deadline_ns {
                fired[i] = Some(sigs[i]);
                if let Some(skips) = (nows[i] - slot.deadline_ns).checked_div(slot.interval_ns) {
                    slot.deadline_ns = slot
                        .deadline_ns
                        .saturating_add((skips + 1).saturating_mul(slot.interval_ns));
                } else {
                    slot.armed = false;
                    slot.deadline_ns = 0;
                }
            }
            i += 1;
        }
        fired
    }
}

/// Notification target for an expired POSIX timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerNotify {
    None,
    ProcessSignal(u32),
    ThreadSignal { tid: u32, sig: u32 },
}

#[derive(Debug, Clone, Copy)]
struct PosixTimer {
    active: bool,
    clock: u64,
    notify: TimerNotify,
    armed: bool,
    deadline_ns: u64,
    interval_ns: u64,
    overrun: i32,
}

impl PosixTimer {
    const fn empty() -> Self {
        Self {
            active: false,
            clock: 0,
            notify: TimerNotify::None,
            armed: false,
            deadline_ns: 0,
            interval_ns: 0,
            overrun: 0,
        }
    }
}

/// Fixed-capacity per-process POSIX timer table (`timer_create` .. `timer_delete`).
pub struct PosixTimerTable {
    timers: [PosixTimer; MAX_POSIX_TIMERS],
}

impl Default for PosixTimerTable {
    fn default() -> Self {
        Self::new()
    }
}

impl PosixTimerTable {
    /// Create an empty POSIX timer table.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            timers: [PosixTimer::empty(); MAX_POSIX_TIMERS],
        }
    }

    /// Clear all POSIX timers (called on `execve`).
    pub fn clear_all(&mut self) {
        self.timers = [PosixTimer::empty(); MAX_POSIX_TIMERS];
    }

    /// Create a new POSIX timer for `clock` (`CLOCK_REALTIME` or `CLOCK_MONOTONIC`).
    ///
    /// # Errors
    /// Returns `-EINVAL` for unsupported clocks or invalid `sigevent`, or `-EAGAIN` if full.
    pub fn create(&mut self, clock: u64, ev: Option<SigEvent>) -> Result<i32, i64> {
        if clock != clock_id::CLOCK_REALTIME && clock != clock_id::CLOCK_MONOTONIC {
            return Err(-errno::EINVAL);
        }
        let notify = match ev {
            None => TimerNotify::ProcessSignal(signal::SIGALRM),
            Some(e) => {
                let signo = if e.sigev_signo == 0 {
                    signal::SIGALRM
                } else {
                    u32::try_from(e.sigev_signo).map_err(|_| -errno::EINVAL)?
                };
                if !(1..=64).contains(&signo) {
                    return Err(-errno::EINVAL);
                }
                match e.sigev_notify {
                    sigev::SIGEV_NONE => TimerNotify::None,
                    sigev::SIGEV_SIGNAL => TimerNotify::ProcessSignal(signo),
                    sigev::SIGEV_THREAD_ID => {
                        let tid = u32::try_from(e.sigev_tid).map_err(|_| -errno::EINVAL)?;
                        if tid == 0 {
                            return Err(-errno::EINVAL);
                        }
                        TimerNotify::ThreadSignal { tid, sig: signo }
                    }
                    _ => return Err(-errno::EINVAL),
                }
            }
        };
        for (idx, slot) in self.timers.iter_mut().enumerate() {
            if !slot.active {
                *slot = PosixTimer {
                    active: true,
                    clock,
                    notify,
                    armed: false,
                    deadline_ns: 0,
                    interval_ns: 0,
                    overrun: 0,
                };
                return Ok(i32::try_from(idx).unwrap_or(0));
            }
        }
        Err(-errno::EAGAIN)
    }

    /// Read the clock ID of an active timer.
    ///
    /// # Errors
    /// Returns `-EINVAL` if `timer_id` is invalid or inactive.
    pub fn clock_of(&self, timer_id: i32) -> Result<u64, i64> {
        let idx = usize::try_from(timer_id).map_err(|_| -errno::EINVAL)?;
        let slot = self
            .timers
            .get(idx)
            .filter(|t| t.active)
            .ok_or(-errno::EINVAL)?;
        Ok(slot.clock)
    }

    /// Read remaining time and interval for `timer_id` at `now_ns`.
    ///
    /// # Errors
    /// Returns `-EINVAL` if `timer_id` is invalid or inactive.
    pub fn gettime(&self, timer_id: i32, now_ns: u64) -> Result<ITimerSpec, i64> {
        let idx = usize::try_from(timer_id).map_err(|_| -errno::EINVAL)?;
        let slot = self
            .timers
            .get(idx)
            .filter(|t| t.active)
            .ok_or(-errno::EINVAL)?;
        let rem = if slot.armed {
            slot.deadline_ns.saturating_sub(now_ns)
        } else {
            0
        };
        Ok(ITimerSpec {
            it_interval: ns_to_timespec(slot.interval_ns),
            it_value: ns_to_timespec(rem),
        })
    }

    /// Arm or disarm `timer_id`, returning the previous `ITimerSpec`.
    ///
    /// # Errors
    /// Returns `-EINVAL` for invalid `timer_id` or malformed `ITimerSpec`.
    pub fn settime(
        &mut self,
        timer_id: i32,
        flags: u64,
        new_spec: ITimerSpec,
        now_ns: u64,
    ) -> Result<ITimerSpec, i64> {
        let prev = self.gettime(timer_id, now_ns)?;
        let value_ns = timespec_to_ns(new_spec.it_value)?;
        let interval_ns = timespec_to_ns(new_spec.it_interval)?;
        let idx = usize::try_from(timer_id).map_err(|_| -errno::EINVAL)?;
        let slot = &mut self.timers[idx];
        if value_ns == 0 {
            slot.armed = false;
            slot.deadline_ns = 0;
            slot.interval_ns = 0;
            slot.overrun = 0;
        } else {
            let deadline_ns = if (flags & sigev::TIMER_ABSTIME) != 0 {
                value_ns
            } else {
                now_ns.saturating_add(value_ns)
            };
            slot.armed = true;
            slot.deadline_ns = deadline_ns;
            slot.interval_ns = interval_ns;
            slot.overrun = 0;
        }
        Ok(prev)
    }

    /// Return the overrun count for `timer_id`.
    ///
    /// # Errors
    /// Returns `-EINVAL` if `timer_id` is invalid or inactive.
    pub fn getoverrun(&self, timer_id: i32) -> Result<i32, i64> {
        let idx = usize::try_from(timer_id).map_err(|_| -errno::EINVAL)?;
        let slot = self
            .timers
            .get(idx)
            .filter(|t| t.active)
            .ok_or(-errno::EINVAL)?;
        Ok(slot.overrun)
    }

    /// Delete an active POSIX timer.
    ///
    /// # Errors
    /// Returns `-EINVAL` if `timer_id` is invalid or inactive.
    pub fn delete(&mut self, timer_id: i32) -> Result<(), i64> {
        let idx = usize::try_from(timer_id).map_err(|_| -errno::EINVAL)?;
        let slot = self
            .timers
            .get_mut(idx)
            .filter(|t| t.active)
            .ok_or(-errno::EINVAL)?;
        *slot = PosixTimer::empty();
        Ok(())
    }

    /// Poll all active POSIX timers against `(realtime_ns, monotonic_ns)` and invoke `on_fire`
    /// for each timer that expires.
    pub fn poll_expired(
        &mut self,
        realtime_ns: u64,
        monotonic_ns: u64,
        mut on_fire: impl FnMut(TimerNotify),
    ) {
        for slot in &mut self.timers {
            if !slot.active || !slot.armed {
                continue;
            }
            let now = if slot.clock == clock_id::CLOCK_REALTIME {
                realtime_ns
            } else {
                monotonic_ns
            };
            if now < slot.deadline_ns {
                continue;
            }
            if let Some(extra) = (now - slot.deadline_ns).checked_div(slot.interval_ns) {
                slot.overrun = i32::try_from(extra).unwrap_or(i32::MAX);
                slot.deadline_ns = slot
                    .deadline_ns
                    .saturating_add((extra + 1).saturating_mul(slot.interval_ns));
            } else {
                slot.armed = false;
                slot.deadline_ns = 0;
                slot.overrun = 0;
            }
            on_fire(slot.notify);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_getres_reports_real_and_coarse_resolutions() {
        assert_eq!(
            clock_resolution_ns(clock_id::CLOCK_MONOTONIC, 62_500_000),
            Ok(16)
        );
        assert_eq!(
            clock_resolution_ns(clock_id::CLOCK_REALTIME, 1_000_000_000),
            Ok(1)
        );
        assert_eq!(
            clock_resolution_ns(clock_id::CLOCK_MONOTONIC_COARSE, 62_500_000),
            Ok(COARSE_RES_NS)
        );
        assert_eq!(clock_resolution_ns(99, 62_500_000), Err(-errno::EINVAL));
    }

    #[test]
    fn itimer_real_virtual_and_prof_fire_expected_signals() {
        let mut timers = ItimerState::default();
        timers
            .set(
                itimer::ITIMER_REAL,
                ITimerVal {
                    it_interval: Timeval {
                        tv_sec: 0,
                        tv_usec: 10_000,
                    },
                    it_value: Timeval {
                        tv_sec: 0,
                        tv_usec: 20_000,
                    },
                },
                1_000_000,
            )
            .unwrap();
        timers
            .set(
                itimer::ITIMER_VIRTUAL,
                ITimerVal {
                    it_interval: Timeval {
                        tv_sec: 0,
                        tv_usec: 0,
                    },
                    it_value: Timeval {
                        tv_sec: 0,
                        tv_usec: 5_000,
                    },
                },
                0,
            )
            .unwrap();
        assert_eq!(
            timers.poll_expired(21_000_000, 5_000_000, 0),
            [Some(signal::SIGALRM), Some(signal::SIGVTALRM), None]
        );
        // Periodic ITIMER_REAL stays armed; one-shot ITIMER_VIRTUAL disarms.
        assert_eq!(
            timers
                .get(itimer::ITIMER_REAL, 21_000_000)
                .unwrap()
                .it_value,
            Timeval {
                tv_sec: 0,
                tv_usec: 10_000
            }
        );
        assert_eq!(
            timers
                .get(itimer::ITIMER_VIRTUAL, 5_000_000)
                .unwrap()
                .it_value,
            Timeval {
                tv_sec: 0,
                tv_usec: 0
            }
        );
    }

    #[test]
    fn posix_timer_lifecycle_abstime_overrun_and_exec_clear() {
        let mut table = PosixTimerTable::new();
        let tid = table
            .create(
                clock_id::CLOCK_MONOTONIC,
                Some(SigEvent {
                    sigev_value: 0,
                    sigev_signo: 30,
                    sigev_notify: sigev::SIGEV_THREAD_ID,
                    sigev_tid: 7,
                    pad: [0; 11],
                }),
            )
            .unwrap();
        table
            .settime(
                tid,
                sigev::TIMER_ABSTIME,
                ITimerSpec {
                    it_interval: Timespec {
                        tv_sec: 0,
                        tv_nsec: 10_000_000,
                    },
                    it_value: Timespec {
                        tv_sec: 0,
                        tv_nsec: 50_000_000,
                    },
                },
                10_000_000,
            )
            .unwrap();

        let mut fired = [None; 4];
        let mut count = 0;
        table.poll_expired(0, 75_000_000, |notify| {
            fired[count] = Some(notify);
            count += 1;
        });
        assert_eq!(count, 1);
        assert_eq!(
            fired[0],
            Some(TimerNotify::ThreadSignal { tid: 7, sig: 30 })
        );
        assert_eq!(table.getoverrun(tid), Ok(2));

        table.clear_all();
        assert_eq!(table.gettime(tid, 75_000_000), Err(-errno::EINVAL));
    }
}
