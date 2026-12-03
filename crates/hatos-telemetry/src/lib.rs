//! Guest-only thermal, CPU, memory, and bounded runtime-filesystem telemetry.
use std::{
    fs,
    path::{Path, PathBuf},
};

/// A display-ready measurement; absent readings never masquerade as zero.
#[derive(Debug, Clone)]
pub struct Reading {
    pub title: String,
    pub value: String,
    pub detail: String,
    pub fraction: f64,
    pub available: bool,
}
impl Reading {
    fn unavailable(title: &str, detail: &str) -> Self {
        Self {
            title: title.into(),
            value: "Unavailable".into(),
            detail: detail.into(),
            fraction: 0.0,
            available: false,
        }
    }
    fn measured(title: &str, value: String, detail: String, fraction: f64) -> Self {
        Self {
            title: title.into(),
            value,
            detail,
            fraction: fraction.clamp(0.0, 1.0),
            available: true,
        }
    }
}
#[derive(Clone, Copy, Debug)]
struct Cpu {
    total: u64,
    idle: u64,
}
fn cpu(text: &str) -> Option<Cpu> {
    let mut words = text
        .lines()
        .find(|line| line.starts_with("cpu "))?
        .split_whitespace();
    words.next()?;
    // Guest/guest_nice are already included in user/nice; don't count them twice.
    let ticks: Vec<u64> = words
        .take(8)
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    if ticks.len() != 8 {
        return None;
    }
    Some(Cpu {
        total: ticks.iter().try_fold(0u64, |sum, n| sum.checked_add(*n))?,
        idle: ticks[3].checked_add(ticks[4])?,
    })
}
#[expect(
    clippy::cast_precision_loss,
    reason = "Ratios tolerate sub-tick floating-point rounding"
)]
fn cpu_usage(before: Cpu, after: Cpu) -> Option<f64> {
    let total = after.total.checked_sub(before.total)?;
    let idle = after.idle.checked_sub(before.idle)?;
    if total == 0 || idle > total {
        return None;
    }
    Some((total - idle) as f64 / total as f64)
}
fn field(text: &str, name: &str) -> Option<f64> {
    let value: f64 = text
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key == name).then_some(value)
        })?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    (value.is_finite() && value >= 0.0).then_some(value)
}
fn memory(text: &str) -> Option<(f64, f64)> {
    let total = field(text, "MemTotal")?;
    let available = field(text, "MemAvailable")?;
    (total > 0.0 && available <= total).then_some((total - available, total))
}

/// Stateful sampler; CPU utilization requires two samples.
pub struct Sampler {
    root: PathBuf,
    previous_cpu: Option<Cpu>,
}
impl Default for Sampler {
    fn default() -> Self {
        Self {
            root: PathBuf::from("/"),
            previous_cpu: None,
        }
    }
}
impl Sampler {
    /// Sample the kernel interfaces. Each missing source affects only its gauge.
    #[must_use]
    pub fn sample(&mut self) -> [Reading; 4] {
        let temperature = self.temperature();
        let current = fs::read_to_string(self.root.join("proc/stat"))
            .ok()
            .and_then(|s| cpu(&s));
        let fraction = self
            .previous_cpu
            .zip(current)
            .and_then(|(before, after)| cpu_usage(before, after));
        self.previous_cpu = current;
        let cpu = fraction.map_or_else(
            || Reading::unavailable("CPU usage", "Waiting for two valid samples"),
            |fraction| {
                Reading::measured(
                    "CPU usage",
                    format!("{:.1}%", fraction * 100.0),
                    "All guest CPUs · 1 s interval".into(),
                    fraction,
                )
            },
        );
        let ram = fs::read_to_string(self.root.join("proc/meminfo"))
            .ok()
            .and_then(|s| memory(&s))
            .map_or_else(
                || Reading::unavailable("RAM usage", "MemAvailable not reported"),
                |(used, total)| {
                    Reading::measured(
                        "RAM usage",
                        format!("{:.1}%", used / total * 100.0),
                        format!("{:.0} / {:.0} MiB", used / 1024.0, total / 1024.0),
                        used / total,
                    )
                },
            );
        let runtime = filesystem(&self.root.join("run")).map_or_else(
            || Reading::unavailable("Runtime filesystem", "/run has no bounded capacity"),
            |(used, total)| {
                Reading::measured(
                    "Runtime filesystem",
                    format!("{:.1}%", used / total * 100.0),
                    format!(
                        "/run · {:.1} / {:.0} MiB RAM-backed",
                        used / 1_048_576.0,
                        total / 1_048_576.0
                    ),
                    used / total,
                )
            },
        );
        [temperature, cpu, ram, runtime]
    }
    fn temperature(&self) -> Reading {
        let Ok(entries) = fs::read_dir(self.root.join("sys/class/thermal")) else {
            return Reading::unavailable("SoC temperature", "No thermal zones reported");
        };
        let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let kind = fs::read_to_string(path.join("type")).unwrap_or_default();
            if !kind.contains("cpu") && !kind.contains("soc") {
                continue;
            }
            if let Some(temp) = fs::read_to_string(path.join("temp"))
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
            {
                let degrees = f64::from(temp) / 1000.0;
                return Reading::measured(
                    "SoC temperature",
                    format!("{degrees:.1} C"),
                    "QEMU emulated / 0-100 C scale".into(),
                    degrees / 100.0,
                );
            }
        }
        Reading::unavailable("SoC temperature", "No readable CPU/SoC thermal zone")
    }
}

#[expect(
    unsafe_code,
    reason = "POSIX statvfs writes a platform-defined filesystem statistics structure"
)]
fn filesystem(path: &Path) -> Option<(f64, f64)> {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stats = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: path is NUL-terminated and stats points to writable, correctly sized storage.
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: Successful statvfs initialized the complete structure.
    let stats = unsafe { stats.assume_init() };
    filesystem_counters(stats.f_blocks, stats.f_frsize, stats.f_bfree)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "Filesystem byte ratios tolerate floating-point rounding"
)]
fn filesystem_counters(blocks: u64, fragment_size: u64, free: u64) -> Option<(f64, f64)> {
    if blocks == 0 || fragment_size == 0 || free > blocks {
        return None;
    }
    let total = blocks as f64 * fragment_size as f64;
    let used = (blocks - free) as f64 * fragment_size as f64;
    Some((used, total))
}
#[cfg(test)]
mod tests {
    use super::{cpu, cpu_usage, filesystem_counters, memory};
    #[test]
    fn cpu_counts_guest_ticks_once_and_uses_deltas() -> Result<(), &'static str> {
        let before = cpu("cpu 10 0 10 80 0 0 0 0 5 0").ok_or("before")?;
        let after = cpu("cpu 30 0 20 150 0 0 0 0 15 0").ok_or("after")?;
        assert!((cpu_usage(before, after).ok_or("delta")? - 0.3).abs() < 0.00001);
        assert!(cpu_usage(before, before).is_none());
        assert!(cpu_usage(after, before).is_none());
        assert!(cpu("cpu broken").is_none());
        Ok(())
    }
    #[test]
    fn memory_uses_available_and_rejects_bad_counters() {
        assert_eq!(
            memory("MemTotal: 1024 kB\nMemAvailable: 256 kB"),
            Some((768.0, 1024.0))
        );
        for text in [
            "",
            "MemTotal: 0\nMemAvailable: 0",
            "MemTotal: 1\nMemAvailable: 2",
            "MemTotal: NaN\nMemAvailable: 0",
        ] {
            assert!(memory(text).is_none());
        }
    }

    use super::{Cpu, Sampler, field};
    use proptest::prelude::*;
    use std::{fs, path::Path};

    fn write(root: &Path, path: &str, contents: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn fixture() -> (tempfile::TempDir, Sampler) {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "proc/stat", "cpu 10 0 10 80 0 0 0 0\n");
        write(
            dir.path(),
            "proc/meminfo",
            "MemTotal: 1024 kB\nMemAvailable: 256 kB\n",
        );
        write(
            dir.path(),
            "sys/class/thermal/thermal_zone0/type",
            "cpu-thermal\n",
        );
        write(
            dir.path(),
            "sys/class/thermal/thermal_zone0/temp",
            "42500\n",
        );
        fs::create_dir(dir.path().join("run")).unwrap();
        let sampler = Sampler {
            root: dir.path().to_path_buf(),
            previous_cpu: None,
        };
        (dir, sampler)
    }

    mod positive {
        use super::*;

        #[test]
        fn cpu_idle_delta_equal_to_total_returns_zero() {
            let before = Cpu {
                total: 100,
                idle: 60,
            };
            let after = Cpu {
                total: 120,
                idle: 80,
            };
            assert_eq!(cpu_usage(before, after), Some(0.0));
        }

        #[test]
        fn filesystem_free_equal_to_capacity_returns_zero_used() {
            assert_eq!(filesystem_counters(10, 4, 10), Some((0.0, 40.0)));
        }

        #[test]
        fn sampler_reads_a_fake_root_end_to_end() {
            let (dir, mut sampler) = fixture();
            let first = sampler.sample();
            assert!(!first[1].available);
            assert_eq!(first[1].detail, "Waiting for two valid samples");
            assert_eq!(first[0].value, "42.5 C");
            assert!(first[0].available && first[2].available && first[3].available);
            write(dir.path(), "proc/stat", "cpu 30 0 20 150 0 0 0 0\n");
            let second = sampler.sample();
            assert!(second[1].available);
            assert_eq!(second[1].value, "30.0%");
            assert!((0.0..=1.0).contains(&second[1].fraction));
            assert!(second[0].available && second[2].available && second[3].available);
        }

        #[test]
        fn temperature_skips_non_cpu_zones() {
            let (dir, sampler) = fixture();
            write(
                dir.path(),
                "sys/class/thermal/thermal_zone0/type",
                "gpu-thermal",
            );
            write(dir.path(), "sys/class/thermal/thermal_zone0/temp", "90000");
            write(
                dir.path(),
                "sys/class/thermal/thermal_zone1/type",
                "cpu-thermal",
            );
            write(dir.path(), "sys/class/thermal/thermal_zone1/temp", "42500");
            let reading = sampler.temperature();
            assert!(reading.available);
            assert_eq!(reading.value, "42.5 C");
        }
    }

    mod negative {
        use super::*;

        #[test]
        fn filesystem_zero_blocks_is_rejected() {
            assert_eq!(filesystem_counters(0, 4, 0), None);
        }

        #[test]
        fn filesystem_zero_fragment_size_is_rejected() {
            assert_eq!(filesystem_counters(10, 0, 5), None);
        }

        #[test]
        fn filesystem_free_above_capacity_is_rejected() {
            assert_eq!(filesystem_counters(10, 4, 11), None);
        }

        #[test]
        fn cpu_rejects_malformed_lines() {
            for input in [
                "cpu 1 2 3 4 5 6 7",
                "cpu 1 2 3 4 5 6 7 bad",
                "cpu0 1 2 3 4 5 6 7 8",
                "cpu 18446744073709551615 1 0 0 0 0 0 0",
            ] {
                assert!(cpu(input).is_none(), "{input}");
            }
        }

        #[test]
        fn field_rejects_nan_inf_negative_and_empty_values() {
            for value in ["NaN", "inf", "-inf", "-1", ""] {
                assert!(
                    field(&format!("MemTotal: {value}"), "MemTotal").is_none(),
                    "{value}"
                );
            }
        }

        #[test]
        fn garbage_temperature_falls_through_to_unavailable() {
            let (dir, sampler) = fixture();
            for value in ["abc", "", "99999999999"] {
                write(dir.path(), "sys/class/thermal/thermal_zone0/temp", value);
                let reading = sampler.temperature();
                assert!(!reading.available);
                assert_eq!(reading.value, "Unavailable");
            }
        }

        #[test]
        fn memory_available_greater_than_total_is_rejected() {
            assert!(memory("MemTotal: 1024 kB\nMemAvailable: 1025 kB").is_none());
        }
    }

    mod robustness {
        use super::*;

        #[test]
        fn temperature_extremes_are_clamped() {
            let (dir, sampler) = fixture();
            for (input, value, fraction) in [("-5000", "-5.0 C", 0.0), ("200000", "200.0 C", 1.0)] {
                write(dir.path(), "sys/class/thermal/thermal_zone0/temp", input);
                let reading = sampler.temperature();
                assert!(reading.available);
                assert_eq!(reading.value, value);
                assert_eq!(reading.fraction, fraction);
            }
        }

        #[test]
        fn cpu_counter_wrap_or_reset_is_unavailable_not_negative() {
            let (dir, mut sampler) = fixture();
            assert!(!sampler.sample()[1].available);
            write(dir.path(), "proc/stat", "cpu 1 0 1 8 0 0 0 0\n");
            let reading = &sampler.sample()[1];
            assert!(!reading.available);
            assert_eq!(reading.value, "Unavailable");
        }

        proptest! {
            #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
            #[test]
            fn fractions_are_always_in_unit_range(
                a in prop_oneof![any::<u64>(), 0u64..=1000, (u64::MAX - 1000)..=u64::MAX],
                b in prop_oneof![any::<u64>(), 0u64..=1000, (u64::MAX - 1000)..=u64::MAX],
                c in prop_oneof![any::<u64>(), 0u64..=1000, (u64::MAX - 1000)..=u64::MAX],
                d in prop_oneof![any::<u64>(), 0u64..=1000, (u64::MAX - 1000)..=u64::MAX],
                total in prop_oneof![any::<u64>(), 0u64..=1000, (u64::MAX - 1000)..=u64::MAX],
                available in prop_oneof![any::<u64>(), 0u64..=1000, (u64::MAX - 1000)..=u64::MAX],
                extra in ".{0,32}",
            ) {
                if let Some(fraction) = cpu_usage(Cpu { total: a, idle: b }, Cpu { total: c, idle: d }) {
                    prop_assert!((0.0..=1.0).contains(&fraction));
                }
                let text = format!("MemTotal: {total} kB\nMemAvailable: {available} kB\n{extra}");
                if let Some((used, total)) = memory(&text) {
                    prop_assert!(used >= 0.0 && used <= total);
                }
            }
        }

        #[test]
        fn unreadable_files_leave_other_gauges_intact() {
            let (dir, mut sampler) = fixture();
            fs::remove_file(dir.path().join("proc/stat")).unwrap();
            let readings = sampler.sample();
            assert!(!readings[1].available);
            assert_eq!(readings[1].value, "Unavailable");
            assert!(readings[2].available);
            assert_eq!(readings[2].value, "75.0%");
            assert!(readings[0].available && readings[3].available);
        }
    }
}

#[cfg(test)]
mod missing_sources {
    #[test]
    fn missing_sources_are_unavailable_not_fake_zeroes() {
        let mut sampler = super::Sampler {
            root: std::path::PathBuf::from("/proc/self/hatos-missing-directory"),
            previous_cpu: None,
        };
        for reading in sampler.sample() {
            assert!(!reading.available);
            assert_eq!(reading.value, "Unavailable");
        }
    }
}
