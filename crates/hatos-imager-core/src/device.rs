//! Destination device model, safety evaluation, and host discovery.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::targets::{MediaKind, TargetProfile};

/// Bus or backing transport of a candidate destination device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeviceTransport {
    /// USB mass-storage or USB card reader.
    Usb,
    /// Built-in MMC/SD host controller.
    Mmc,
    /// Regular local file on the host filesystem.
    File,
    /// Internal `NVMe` drive.
    Nvme,
    /// Internal SATA/ATA drive.
    Sata,
    /// Unrecognized or virtual transport.
    Other,
}

/// Metadata describing a candidate destination device or image file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCandidate {
    /// Stable device path (e.g. `/dev/disk/by-id/...` or a local file path).
    pub path: PathBuf,
    /// Human-readable label shown in tables and UI pickers.
    pub display_name: String,
    /// Underlying transport.
    pub transport: DeviceTransport,
    /// Total capacity in bytes.
    pub size_bytes: u64,
    /// Logical sector size in bytes (512 for standard SD/MBR cards).
    pub logical_block_size: u32,
    /// Whether the OS marks this device as removable media.
    pub removable: bool,
    /// Whether this disk backs a host system mount (e.g. `/`, `/boot`, swap).
    pub is_system_disk: bool,
    /// Active mountpoints or swap consumers currently holding the device.
    pub active_mounts: Vec<PathBuf>,
    /// Whether the kernel reports the device as read-only.
    pub read_only: bool,
    /// Hardware vendor string, if available.
    pub vendor: Option<String>,
    /// Hardware model string, if available.
    pub model: Option<String>,
    /// Hardware serial number, if available.
    pub serial: Option<String>,
}

/// Result of evaluating a [`DeviceCandidate`] against a [`TargetProfile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum Eligibility {
    /// Safe and compatible with the requested target.
    Ready,
    /// Rejected for one or more explicit safety or compatibility reasons.
    Blocked {
        /// Human-readable explanations for why flashing is blocked.
        reasons: Vec<String>,
    },
}

impl Eligibility {
    /// Return `true` when the device passed all safety checks.
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }
}

/// Evaluate whether `device` is safe and compatible with `target`.
///
/// This function is pure and deterministic so safety rules can be exhaustively
/// unit-tested without physical hardware.
#[must_use]
pub fn evaluate_device(device: &DeviceCandidate, target: &TargetProfile) -> Eligibility {
    let mut reasons = Vec::new();

    if device.is_system_disk {
        reasons.push("device backs a host system filesystem".into());
    }
    if device.read_only {
        reasons.push("device is read-only".into());
    }
    if !device.active_mounts.is_empty() {
        let list = device
            .active_mounts
            .iter()
            .map(|point| point.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        reasons.push(format!("device has active mounts: {list}"));
    }

    match target.media_kind {
        MediaKind::SdCard => {
            if !device.removable {
                reasons.push("SD card target requires removable media".into());
            }
            if !matches!(
                device.transport,
                DeviceTransport::Usb | DeviceTransport::Mmc
            ) {
                reasons.push("SD card target requires a USB or MMC card reader".into());
            }
        }
        MediaKind::UsbMassStorage => {
            if !device.removable {
                reasons.push("USB target requires removable media".into());
            }
            if device.transport != DeviceTransport::Usb {
                reasons.push("USB target requires a USB mass-storage device".into());
            }
        }
        MediaKind::LocalImageFile => {
            if device.transport != DeviceTransport::File {
                reasons.push("local-image target requires a regular host file path".into());
            }
        }
        MediaKind::Uf2Volume => {
            if !device.removable || device.transport != DeviceTransport::Usb {
                reasons.push("UF2 target requires a removable USB bootloader volume".into());
            }
        }
    }

    if target.min_capacity_bytes > 0 && device.size_bytes < target.min_capacity_bytes {
        reasons.push(format!(
            "device size {} bytes is smaller than target minimum {} bytes",
            device.size_bytes, target.min_capacity_bytes
        ));
    }
    if let Some(max_bytes) = target.max_capacity_bytes
        && device.size_bytes > max_bytes
    {
        reasons.push(format!(
            "device size {} bytes exceeds safety ceiling {} bytes",
            device.size_bytes, max_bytes
        ));
    }
    if let Some(required_sector) = target.required_sector_bytes
        && device.logical_block_size != required_sector
    {
        reasons.push(format!(
            "expected {required_sector}-byte logical sectors, found {} bytes",
            device.logical_block_size
        ));
    }

    if reasons.is_empty() {
        Eligibility::Ready
    } else {
        Eligibility::Blocked { reasons }
    }
}

/// Discover candidate destination devices on the host for `target`.
///
/// On Linux, SD and USB targets scan `/dev/disk/by-id/` and inspect sysfs
/// metadata via `hatos-image::card_sys` without requiring root privileges.
#[must_use]
pub fn discover_devices(target: &TargetProfile) -> Vec<DeviceCandidate> {
    match target.media_kind {
        MediaKind::LocalImageFile => Vec::new(),
        MediaKind::SdCard | MediaKind::UsbMassStorage | MediaKind::Uf2Volume => {
            discover_block_devices()
        }
    }
}

#[cfg(target_os = "linux")]
fn discover_block_devices() -> Vec<DeviceCandidate> {
    use std::{collections::HashSet, fs};

    use hatos_image::card_sys::{self, DeviceNumber, Transport};

    let by_id_dir = Path::new("/dev/disk/by-id");
    let Ok(entries) = fs::read_dir(by_id_dir) else {
        return Vec::new();
    };

    let Ok(mounts) = card_sys::mounts() else {
        return Vec::new();
    };
    let Ok(root_disks) = card_sys::root_disks(&mounts) else {
        return Vec::new();
    };
    let mut seen: HashSet<DeviceNumber> = HashSet::new();
    let mut candidates = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(name) = card_sys::by_id_name(&path) else {
            continue;
        };
        let Ok(devnum) = card_sys::linked_device(&path) else {
            continue;
        };
        if !seen.insert(devnum) {
            continue;
        }
        let Ok(disk) = card_sys::sys_disk(devnum) else {
            continue;
        };
        let size_sectors = fs::read_to_string(disk.path.join("size"))
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let logical_block_size = fs::read_to_string(disk.path.join("queue/logical_block_size"))
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
            .unwrap_or(512);
        let read_only =
            fs::read_to_string(disk.path.join("ro")).is_ok_and(|text| text.trim() == "1");
        let transport = match disk.transport {
            Some(Transport::Usb) => DeviceTransport::Usb,
            Some(Transport::Mmc) => DeviceTransport::Mmc,
            None => DeviceTransport::Other,
        };
        let active_mounts: Vec<PathBuf> = mounts
            .iter()
            .filter(|(mounted_dev, _)| {
                *mounted_dev == devnum
                    || disk
                        .partitions
                        .iter()
                        .any(|(_, part)| *part == *mounted_dev)
            })
            .map(|(_, point)| point.clone())
            .collect();
        let [vendor, model, serial] = read_sysfs_identity(&disk.path);
        let display_name = format_display_name(
            vendor.as_deref(),
            model.as_deref(),
            name,
            size_sectors.saturating_mul(512),
        );
        candidates.push(DeviceCandidate {
            path,
            display_name,
            transport,
            size_bytes: size_sectors.saturating_mul(512),
            logical_block_size,
            removable: disk.removable,
            is_system_disk: root_disks.contains(&devnum),
            active_mounts,
            read_only,
            vendor,
            model,
            serial,
        });
    }

    candidates.sort_by(|left, right| left.path.cmp(&right.path));
    candidates
}

#[cfg(not(target_os = "linux"))]
fn discover_block_devices() -> Vec<DeviceCandidate> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn read_sysfs_identity(sys_path: &Path) -> [Option<String>; 3] {
    use std::fs;

    let read_opt = |rel: &str| {
        fs::read_to_string(sys_path.join(rel))
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    [
        read_opt("device/vendor"),
        read_opt("device/model"),
        read_opt("device/serial"),
    ]
}

/// Format a human-readable device label from optional vendor/model strings.
#[must_use]
pub fn format_display_name(
    vendor: Option<&str>,
    model: Option<&str>,
    fallback_name: &str,
    size_bytes: u64,
) -> String {
    let label = match (vendor, model) {
        (Some(v), Some(m)) => format!("{v} {m}"),
        (None, Some(m)) => m.to_owned(),
        (Some(v), None) => v.to_owned(),
        (None, None) => fallback_name.to_owned(),
    };
    format!("{label} ({})", format_bytes(size_bytes))
}

/// Format a byte count using binary units (`B`, `KiB`, `MiB`, `GiB`, `TiB`).
#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes;
    let mut unit = 0;
    while value >= 1024 && unit + 1 < UNITS.len() {
        value /= 1024;
        unit += 1;
    }
    format!("{value} {}", UNITS[unit])
}
