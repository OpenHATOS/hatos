//! Pure dynamic CPU frequency scaling and thermal throttling policy for BCM2837.

/// Thermal zone operating level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThermalLevel {
    Normal,
    Warm,
    Hot,
    Critical,
}

impl ThermalLevel {
    /// Human-readable level name for `/proc/thermal` and kernel logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Warm => "warm",
            Self::Hot => "hot",
            Self::Critical => "critical",
        }
    }
}

const WARM_ENTER_MC: u32 = 75_000;
const HOT_ENTER_MC: u32 = 80_000;
const CRIT_ENTER_MC: u32 = 85_000;
const HYSTERESIS_MC: u32 = 3_000;

const WARM_CAP_HZ: u32 = 900_000_000;
const HOT_CAP_HZ: u32 = 700_000_000;

/// Stateful thermal throttling policy with hysteresis to avoid clock oscillation.
#[derive(Debug, Clone, Copy)]
pub struct ThermalPolicy {
    pub min_hz: u32,
    pub max_hz: u32,
    pub level: ThermalLevel,
    pub target_hz: u32,
    pub last_mc: u32,
    pub peak_mc: u32,
    pub throttle_events: u64,
}

impl ThermalPolicy {
    /// Create a new policy operating between `min_hz` and `max_hz`.
    #[must_use]
    pub fn new(min_hz: u32, max_hz: u32, initial_mc: u32) -> Self {
        let lo = min_hz.min(max_hz);
        let hi = max_hz.max(lo);
        let mut policy = Self {
            min_hz: lo,
            max_hz: hi,
            level: ThermalLevel::Normal,
            target_hz: hi,
            last_mc: initial_mc,
            peak_mc: initial_mc,
            throttle_events: 0,
        };
        let _ = policy.update(initial_mc);
        policy.throttle_events = 0;
        policy
    }

    /// Evaluate a new `SoC` die temperature reading in millicelsius (`mC`).
    ///
    /// Returns `Some(new_target_hz)` when the target ARM frequency changes.
    pub fn update(&mut self, temp_mc: u32) -> Option<u32> {
        self.last_mc = temp_mc;
        if temp_mc > self.peak_mc {
            self.peak_mc = temp_mc;
        }

        let next_level = match self.level {
            ThermalLevel::Normal => {
                if temp_mc >= CRIT_ENTER_MC {
                    ThermalLevel::Critical
                } else if temp_mc >= HOT_ENTER_MC {
                    ThermalLevel::Hot
                } else if temp_mc >= WARM_ENTER_MC {
                    ThermalLevel::Warm
                } else {
                    ThermalLevel::Normal
                }
            }
            ThermalLevel::Warm => {
                if temp_mc >= CRIT_ENTER_MC {
                    ThermalLevel::Critical
                } else if temp_mc >= HOT_ENTER_MC {
                    ThermalLevel::Hot
                } else if temp_mc <= WARM_ENTER_MC.saturating_sub(HYSTERESIS_MC) {
                    ThermalLevel::Normal
                } else {
                    ThermalLevel::Warm
                }
            }
            ThermalLevel::Hot => {
                if temp_mc >= CRIT_ENTER_MC {
                    ThermalLevel::Critical
                } else if temp_mc <= WARM_ENTER_MC.saturating_sub(HYSTERESIS_MC) {
                    ThermalLevel::Normal
                } else if temp_mc <= HOT_ENTER_MC.saturating_sub(HYSTERESIS_MC) {
                    ThermalLevel::Warm
                } else {
                    ThermalLevel::Hot
                }
            }
            ThermalLevel::Critical => {
                if temp_mc <= WARM_ENTER_MC.saturating_sub(HYSTERESIS_MC) {
                    ThermalLevel::Normal
                } else if temp_mc <= HOT_ENTER_MC.saturating_sub(HYSTERESIS_MC) {
                    ThermalLevel::Warm
                } else if temp_mc <= CRIT_ENTER_MC.saturating_sub(HYSTERESIS_MC) {
                    ThermalLevel::Hot
                } else {
                    ThermalLevel::Critical
                }
            }
        };

        let next_hz = match next_level {
            ThermalLevel::Normal => self.max_hz,
            ThermalLevel::Warm => WARM_CAP_HZ.clamp(self.min_hz, self.max_hz),
            ThermalLevel::Hot => HOT_CAP_HZ.clamp(self.min_hz, self.max_hz),
            ThermalLevel::Critical => self.min_hz,
        };

        let stepped_down = (next_level as u8) > (self.level as u8);
        self.level = next_level;
        if stepped_down && next_hz < self.target_hz {
            self.throttle_events = self.throttle_events.saturating_add(1);
        }

        if next_hz == self.target_hz {
            None
        } else {
            self.target_hz = next_hz;
            Some(next_hz)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_down_across_thresholds_and_hysteresis_prevents_oscillation() {
        let mut p = ThermalPolicy::new(600_000_000, 1_200_000_000, 45_000);
        assert_eq!(p.level, ThermalLevel::Normal);
        assert_eq!(p.target_hz, 1_200_000_000);

        // Just below Warm stays Normal.
        assert_eq!(p.update(74_999), None);
        assert_eq!(p.level, ThermalLevel::Normal);

        // Cross Warm (75 C) -> 900 MHz.
        assert_eq!(p.update(75_000), Some(900_000_000));
        assert_eq!(p.level, ThermalLevel::Warm);
        assert_eq!(p.throttle_events, 1);

        // Cooling slightly to 73 C stays Warm (hysteresis is 3 C -> 72 C).
        assert_eq!(p.update(73_000), None);
        assert_eq!(p.level, ThermalLevel::Warm);

        // Cross Hot (80 C) -> 700 MHz.
        assert_eq!(p.update(80_000), Some(700_000_000));
        assert_eq!(p.level, ThermalLevel::Hot);
        assert_eq!(p.throttle_events, 2);

        // Cross Critical (85 C) -> 600 MHz.
        assert_eq!(p.update(86_500), Some(600_000_000));
        assert_eq!(p.level, ThermalLevel::Critical);
        assert_eq!(p.peak_mc, 86_500);
        assert_eq!(p.throttle_events, 3);

        // Cool to 82 C -> steps back up to Hot (700 MHz).
        assert_eq!(p.update(82_000), Some(700_000_000));
        assert_eq!(p.level, ThermalLevel::Hot);

        // Cool to 71 C -> steps back up to Normal (1.2 GHz).
        assert_eq!(p.update(71_000), Some(1_200_000_000));
        assert_eq!(p.level, ThermalLevel::Normal);
        assert_eq!(p.peak_mc, 86_500);
        assert_eq!(p.throttle_events, 3);
    }

    #[test]
    fn clamps_targets_when_min_equals_max() {
        let mut p = ThermalPolicy::new(700_000_000, 700_000_000, 25_000);
        assert_eq!(p.target_hz, 700_000_000);
        assert_eq!(p.update(90_000), None);
        assert_eq!(p.level, ThermalLevel::Critical);
        assert_eq!(p.target_hz, 700_000_000);
        assert_eq!(p.throttle_events, 0);
    }
}
