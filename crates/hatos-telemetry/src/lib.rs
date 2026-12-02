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
#[expect(
    clippy::cast_precision_loss,
    reason = "Filesystem byte ratios tolerate floating-point rounding"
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
    if stats.f_blocks == 0 || stats.f_frsize == 0 || stats.f_bfree > stats.f_blocks {
        return None;
    }
    let total = stats.f_blocks as f64 * stats.f_frsize as f64;
    let used = (stats.f_blocks - stats.f_bfree) as f64 * stats.f_frsize as f64;
    Some((used, total))
}
#[cfg(test)]
mod tests {
    use super::{cpu, cpu_usage, memory};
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
