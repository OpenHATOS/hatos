//! Linux-compatible text for the SD block devices exposed under procfs and sysfs.

extern crate alloc;

use alloc::{format, string::String};
use core::fmt::Write;

pub const MMC_MAJOR: u32 = 179;
pub const MMC_NAMES: [&str; 8] = [
    "mmcblk0",
    "mmcblk0p1",
    "mmcblk0p2",
    "mmcblk0p3",
    "mmcblk0p4",
    "mmcblk0p5",
    "mmcblk0p6",
    "mmcblk0p7",
];

/// Encode the major and minor in the Linux userspace `dev_t` layout.
#[must_use]
pub const fn makedev(major: u32, minor: u32) -> u64 {
    let major = major as u64;
    let minor = minor as u64;
    (minor & 0xff) | ((major & 0xfff) << 8) | ((minor & !0xff) << 12) | ((major & !0xfff) << 32)
}

#[must_use]
pub fn mmc_minor(name: &str) -> Option<u8> {
    MMC_NAMES
        .iter()
        .position(|entry| *entry == name)
        .and_then(|minor| u8::try_from(minor).ok())
}

#[must_use]
pub fn partitions_text(sectors: [Option<u64>; MMC_NAMES.len()]) -> String {
    let mut out = String::from("major minor  #blocks  name\n\n");
    for (minor, (name, size)) in MMC_NAMES.iter().zip(sectors).enumerate() {
        if let Some(sectors) = size {
            let _ = writeln!(out, "{MMC_MAJOR:>4} {minor:>7} {:>10} {name}", sectors / 2);
        }
    }
    out
}

#[must_use]
pub fn sys_block_text(minor: u8, sectors: u64, attr: &str) -> Option<String> {
    match attr {
        "dev" => Some(format!("{MMC_MAJOR}:{minor}\n")),
        "size" => Some(format!("{sectors}\n")),
        "partition" if minor != 0 => Some(format!("{minor}\n")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sysfs_fields_use_sector_counts_and_linux_device_numbers() {
        assert_eq!(makedev(MMC_MAJOR, 2), 0xb302);
        assert_eq!(makedev(0x1234, 0x5678), 0x1000_0562_3478);
        assert_eq!(mmc_minor("mmcblk0p2"), Some(2));
        assert_eq!(mmc_minor("mmcblk0p02"), None);
        assert_eq!(sys_block_text(2, 8192, "dev").as_deref(), Some("179:2\n"));
        assert_eq!(sys_block_text(2, 8192, "size").as_deref(), Some("8192\n"));
        assert_eq!(sys_block_text(2, 8192, "partition").as_deref(), Some("2\n"));
        assert_eq!(sys_block_text(0, 8192, "partition"), None);
    }

    #[test]
    fn proc_lists_only_existing_partitions_and_uses_kib() {
        assert_eq!(
            partitions_text([
                Some(1024),
                None,
                Some(255),
                None,
                None,
                None,
                None,
                Some(42)
            ]),
            "major minor  #blocks  name\n\n 179       0        512 mmcblk0\n 179       2        127 mmcblk0p2\n 179       7         21 mmcblk0p7\n"
        );
    }
}
