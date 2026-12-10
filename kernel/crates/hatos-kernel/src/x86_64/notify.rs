//! Pollable event counters and clock timers for the x86 guest.
use kernel_core::abi::{clock_id, errno};

const SECOND: i128 = 1_000_000_000;

fn duration([seconds, nanos]: [i64; 2]) -> Result<i128, i64> {
    if seconds < 0 || !(0..SECOND).contains(&i128::from(nanos)) {
        return Err(-errno::EINVAL);
    }
    Ok(i128::from(seconds) * SECOND + i128::from(nanos))
}

fn timespec(nanos: i128) -> [i64; 2] {
    [
        i64::try_from(nanos / SECOND).unwrap_or(i64::MAX),
        i64::try_from(nanos % SECOND).unwrap_or(0),
    ]
}

pub(super) struct Timer {
    clock: u64,
    deadline: Option<i128>,
    interval: i128,
}

impl Timer {
    pub(super) fn new(clock: u64) -> Result<Self, i64> {
        if !matches!(
            clock,
            clock_id::CLOCK_REALTIME | clock_id::CLOCK_MONOTONIC | clock_id::CLOCK_BOOTTIME
        ) {
            return Err(-errno::EINVAL);
        }
        Ok(Self {
            clock,
            deadline: None,
            interval: 0,
        })
    }

    fn now(&self) -> Result<i128, i64> {
        duration(super::clock::gettime(self.clock)?)
    }

    pub(super) fn ready(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| self.now().is_ok_and(|now| now >= deadline))
    }

    pub(super) fn set(
        &mut self,
        flags: u64,
        [is, ins, vs, vns]: [i64; 4],
    ) -> Result<[i64; 4], i64> {
        if flags & !1 != 0 {
            return Err(-errno::EINVAL);
        }
        let interval = duration([is, ins])?;
        let value = duration([vs, vns])?;
        let now = self.now()?;
        let old = self.spec(now);
        self.interval = interval;
        self.deadline = (value != 0).then_some(if flags == 0 { now + value } else { value });
        Ok(old)
    }

    fn spec(&self, now: i128) -> [i64; 4] {
        let [is, ins] = timespec(self.interval);
        let mut remaining = self.deadline.map_or(0, |deadline| deadline - now);
        if remaining <= 0 && self.interval > 0 && self.deadline.is_some() {
            remaining = self.interval - (-remaining).rem_euclid(self.interval);
        }
        let [vs, vns] = timespec(remaining.max(0));
        [is, ins, vs, vns]
    }

    pub(super) fn get(&self) -> Result<[i64; 4], i64> {
        Ok(self.spec(self.now()?))
    }

    pub(super) fn read(&mut self, output: &mut [u8]) -> Result<usize, i64> {
        let bytes = output.get_mut(..8).ok_or(-errno::EINVAL)?;
        let deadline = self.deadline.ok_or(-errno::EAGAIN)?;
        let now = self.now()?;
        if now < deadline {
            return Err(-errno::EAGAIN);
        }
        let count = if self.interval == 0 {
            self.deadline = None;
            1
        } else {
            let count = (now - deadline) / self.interval + 1;
            self.deadline = Some(deadline + count * self.interval);
            u64::try_from(count).unwrap_or(u64::MAX)
        };
        bytes.copy_from_slice(&count.to_ne_bytes());
        Ok(8)
    }
}
