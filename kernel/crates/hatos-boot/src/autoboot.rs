//! Autoboot delay policy (`bootdelay`) and A/B slot boot-argument formatting.

extern crate alloc;

use alloc::{format, string::String};

use crate::{boot::BootSlot, env::EnvStore};

/// Default kernel path inside each ext4 system slot.
pub const DEFAULT_KERNEL_PATH: &str = "/boot/Image";
/// Default autoboot countdown in seconds when `bootdelay` is unset.
pub const DEFAULT_BOOTDELAY_SECS: u32 = 2;
/// Maximum allowed autoboot countdown in seconds.
pub const MAX_BOOTDELAY_SECS: u32 = 30;

/// Parsed U-Boot `bootdelay` behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootDelay {
    /// Wait `N` seconds; any UART byte aborts autoboot and enters `hatos-boot>`.
    Seconds(u32),
    /// Boot immediately without waiting, checking only for an already-queued byte.
    Immediate,
    /// Boot immediately without checking for interrupt keypresses (`bootdelay=-2`).
    NoInterrupt,
    /// Never autoboot; drop straight to `hatos-boot>` (`bootdelay=-1`).
    Disabled,
}

/// Parse `bootdelay` from `env` (defaults to `BootDelay::Seconds(2)` when unset).
#[must_use]
pub fn parse_bootdelay(env: &EnvStore) -> BootDelay {
    let Some(raw) = env.get("bootdelay") else {
        return BootDelay::Seconds(DEFAULT_BOOTDELAY_SECS);
    };
    let Ok(val) = raw.trim().parse::<i32>() else {
        return BootDelay::Seconds(DEFAULT_BOOTDELAY_SECS);
    };
    match val {
        ..=-2 => BootDelay::NoInterrupt,
        -1 => BootDelay::Disabled,
        0 => BootDelay::Immediate,
        n => {
            let secs = u32::try_from(n)
                .unwrap_or(MAX_BOOTDELAY_SECS)
                .min(MAX_BOOTDELAY_SECS);
            BootDelay::Seconds(secs)
        }
    }
}

/// Format the kernel command line for `slot` (`hatos-root-a` or `hatos-root-b`).
#[must_use]
pub fn slot_bootargs(slot: BootSlot, extra: Option<&str>) -> String {
    let base = format!(
        "console=ttyAMA0,115200 rdinit=/init hatos.root=LABEL=hatos-root-{}",
        slot.as_str()
    );
    match extra.map(str::trim).filter(|s| !s.is_empty()) {
        Some(tail) => format!("{base} {tail}"),
        None => base,
    }
}

/// Return the kernel path inside the ext4 slot (`$hatos_kernel_path` or `/boot/Image`).
#[must_use]
pub fn slot_kernel_path(env: &EnvStore) -> &str {
    env.get("hatos_kernel_path")
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_KERNEL_PATH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_uboot_bootdelay_conventions() {
        let mut env = EnvStore::new();
        assert_eq!(
            parse_bootdelay(&env),
            BootDelay::Seconds(DEFAULT_BOOTDELAY_SECS)
        );

        env.set("bootdelay", "0").expect("set 0");
        assert_eq!(parse_bootdelay(&env), BootDelay::Immediate);

        env.set("bootdelay", "-1").expect("set -1");
        assert_eq!(parse_bootdelay(&env), BootDelay::Disabled);

        env.set("bootdelay", "-2").expect("set -2");
        assert_eq!(parse_bootdelay(&env), BootDelay::NoInterrupt);

        env.set("bootdelay", "5").expect("set 5");
        assert_eq!(parse_bootdelay(&env), BootDelay::Seconds(5));

        // Clamp excessive delays to MAX_BOOTDELAY_SECS.
        env.set("bootdelay", "999").expect("set 999");
        assert_eq!(
            parse_bootdelay(&env),
            BootDelay::Seconds(MAX_BOOTDELAY_SECS)
        );
    }

    #[test]
    fn formats_slot_bootargs_and_kernel_path() {
        assert_eq!(
            slot_bootargs(BootSlot::A, None),
            "console=ttyAMA0,115200 rdinit=/init hatos.root=LABEL=hatos-root-a"
        );
        assert_eq!(
            slot_bootargs(BootSlot::B, Some("hatos.target=console.target")),
            "console=ttyAMA0,115200 rdinit=/init hatos.root=LABEL=hatos-root-b hatos.target=console.target"
        );

        let mut env = EnvStore::new();
        assert_eq!(slot_kernel_path(&env), DEFAULT_KERNEL_PATH);
        env.set("hatos_kernel_path", "/boot/test-kernel.img")
            .expect("set path");
        assert_eq!(slot_kernel_path(&env), "/boot/test-kernel.img");
    }
}
