//! Dynamic ARM frequency scaling and thermal throttling via `VideoCore` Property Mailbox.

use crate::{
    drivers::{mailbox, timer},
    kprintln,
    sync::SpinLock,
};
use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicU64, Ordering};
use kernel_core::thermal::ThermalPolicy;

const POLL_INTERVAL_NS: u64 = 2_000_000_000;

struct ThermalState {
    policy: ThermalPolicy,
    current_hz: u32,
}

static THERMAL: SpinLock<Option<ThermalState>> = SpinLock::new(None);
static LAST_POLL_NS: AtomicU64 = AtomicU64::new(0);

/// Initialize the dynamic thermal governor using mailbox ARM min/max clock bounds.
pub fn init() {
    let cur_hz = mailbox::get_clock_rate(mailbox::CLOCK_ARM).unwrap_or(700_000_000);
    let min_hz = mailbox::get_min_clock_rate(mailbox::CLOCK_ARM).unwrap_or(600_000_000);
    let max_hz = mailbox::get_max_clock_rate(mailbox::CLOCK_ARM).unwrap_or(cur_hz);
    let lo = min_hz.min(cur_hz);
    let hi = max_hz.max(cur_hz);
    let temp_mc = mailbox::get_temperature_millicelsius().unwrap_or(25_000);
    let policy = ThermalPolicy::new(lo, hi, temp_mc);
    *THERMAL.lock() = Some(ThermalState {
        policy,
        current_hz: cur_hz,
    });
    LAST_POLL_NS.store(timer::uptime_ns(), Ordering::Relaxed);
}

/// Periodically sample `SoC` die temperature (every 2 s) and step ARM frequency if needed.
pub fn poll_periodic() {
    let now = timer::uptime_ns();
    let prev = LAST_POLL_NS.load(Ordering::Relaxed);
    if now.saturating_sub(prev) < POLL_INTERVAL_NS {
        return;
    }
    if LAST_POLL_NS
        .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }

    let Some(temp_mc) = mailbox::get_temperature_millicelsius() else {
        return;
    };

    let target_change = {
        let mut guard = THERMAL.lock();
        let Some(state) = guard.as_mut() else {
            return;
        };
        state
            .policy
            .update(temp_mc)
            .map(|hz| (hz, state.policy.level.as_str()))
    };

    if let Some((target_hz, level_name)) = target_change {
        let actual_hz =
            mailbox::set_clock_rate(mailbox::CLOCK_ARM, target_hz, false).unwrap_or(target_hz);
        if let Some(state) = THERMAL.lock().as_mut() {
            state.current_hz = actual_hz;
        }
        kprintln!(
            "thermal: state={level_name} temp={}mC arm_clk={} MHz",
            temp_mc,
            actual_hz / 1_000_000
        );
    }
}

/// Format `/proc/thermal` status output.
#[must_use]
pub fn status_text() -> String {
    if let Some(temp_mc) = mailbox::get_temperature_millicelsius()
        && let Some(state) = THERMAL.lock().as_mut()
    {
        let _ = state.policy.update(temp_mc);
    }
    let guard = THERMAL.lock();
    let Some(state) = guard.as_ref() else {
        return String::from("state=uninitialized\n");
    };
    let p = state.policy;
    format!(
        "temp_mc={} temp_c={}.{:03} state={} arm_hz={} target_hz={} min_hz={} max_hz={} peak_mc={} throttles={}\n",
        p.last_mc,
        p.last_mc / 1000,
        p.last_mc % 1000,
        p.level.as_str(),
        state.current_hz,
        p.target_hz,
        p.min_hz,
        p.max_hz,
        p.peak_mc,
        p.throttle_events
    )
}
