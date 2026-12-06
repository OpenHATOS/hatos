//! Target hardware and media profiles supported by `hatos-imager`.

use serde::{Deserialize, Serialize};

/// Minimum capacity for a standard HATOS Raspberry Pi SD card (4 GiB).
pub const RPI_MIN_SD_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Upper safety ceiling for removable SD/USB media (2 TiB).
pub const MAX_REMOVABLE_BYTES: u64 = 1_u64 << 41;
/// Standard SD/MBR logical sector size in bytes.
pub const STANDARD_SECTOR_BYTES: u32 = 512;

/// Target CPU architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Arch {
    /// 64-bit ARM (`aarch64`).
    Aarch64,
    /// 64-bit x86 (`x86_64`).
    X86_64,
    /// ARM Cortex-M0+ (`thumbv6m`, e.g. RP2040).
    Thumbv6m,
    /// Architecture-independent target (e.g. local file testing).
    Any,
}

/// Physical or virtual media transport required by a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MediaKind {
    /// Removable microSD / SD card behind a USB or MMC card reader.
    SdCard,
    /// Local raw disk image file on the host filesystem.
    LocalImageFile,
    /// Removable USB mass-storage drive.
    UsbMassStorage,
    /// USB UF2 mass-storage bootloader volume (e.g. RP2040 BOOTSEL).
    Uf2Volume,
}

/// Implementation status of a registered target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TargetSupport {
    /// Ready to plan, inspect, and write in this release.
    Implemented,
    /// Reserved in the target schema for a future milestone.
    Planned,
}

/// Static description of a media creation target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetProfile {
    /// Stable CLI and catalog identifier (e.g. `rpi3b-sd`).
    pub id: String,
    /// Human-readable target title.
    pub display_name: String,
    /// Concise description shown in CLI tables and GUI cards.
    pub summary: String,
    /// Target CPU architecture.
    pub arch: Arch,
    /// Required media type.
    pub media_kind: MediaKind,
    /// Whether this target is implemented or planned.
    pub support: TargetSupport,
    /// Minimum destination size in bytes (0 for unbounded file targets).
    pub min_capacity_bytes: u64,
    /// Maximum destination size in bytes (`None` for unbounded file targets).
    pub max_capacity_bytes: Option<u64>,
    /// Required logical sector size in bytes, if applicable.
    pub required_sector_bytes: Option<u32>,
    /// Whether first-boot OS customization applies to this target.
    pub supports_customization: bool,
}

impl TargetProfile {
    /// Return `true` when this target is implemented and usable now.
    #[must_use]
    pub const fn is_implemented(&self) -> bool {
        matches!(self.support, TargetSupport::Implemented)
    }
}

/// Registry of known HATOS media targets.
#[derive(Debug, Clone)]
pub struct TargetRegistry {
    targets: Vec<TargetProfile>,
}

impl TargetRegistry {
    /// Construct the built-in target registry.
    ///
    /// Raspberry Pi 3 Model B microSD cards (`rpi3b-sd`) are listed first as
    /// the primary hardware target, followed by `local-image` for QEMU/file
    /// workflows and planned future targets.
    #[must_use]
    pub fn builtin() -> Self {
        Self {
            targets: vec![
                TargetProfile {
                    id: "rpi3b-sd".into(),
                    display_name: "Raspberry Pi 3 Model B (SD Card)".into(),
                    summary: "Bootable HATOS AArch64 microSD card for Raspberry Pi 3 B Rev 1.2."
                        .into(),
                    arch: Arch::Aarch64,
                    media_kind: MediaKind::SdCard,
                    support: TargetSupport::Implemented,
                    min_capacity_bytes: RPI_MIN_SD_BYTES,
                    max_capacity_bytes: Some(MAX_REMOVABLE_BYTES),
                    required_sector_bytes: Some(STANDARD_SECTOR_BYTES),
                    supports_customization: true,
                },
                TargetProfile {
                    id: "local-image".into(),
                    display_name: "Local Disk Image File (QEMU / Dry Run)".into(),
                    summary:
                        "Write and verify a raw disk image into a local host file for QEMU or tests."
                            .into(),
                    arch: Arch::Any,
                    media_kind: MediaKind::LocalImageFile,
                    support: TargetSupport::Implemented,
                    min_capacity_bytes: 0,
                    max_capacity_bytes: None,
                    required_sector_bytes: None,
                    supports_customization: true,
                },
                TargetProfile {
                    id: "rpi4-sd".into(),
                    display_name: "Raspberry Pi 4 / 5 (SD Card)".into(),
                    summary: "Planned AArch64 microSD target for newer Raspberry Pi boards.".into(),
                    arch: Arch::Aarch64,
                    media_kind: MediaKind::SdCard,
                    support: TargetSupport::Planned,
                    min_capacity_bytes: RPI_MIN_SD_BYTES,
                    max_capacity_bytes: Some(MAX_REMOVABLE_BYTES),
                    required_sector_bytes: Some(STANDARD_SECTOR_BYTES),
                    supports_customization: true,
                },
                TargetProfile {
                    id: "usb-disk".into(),
                    display_name: "Generic USB Flash Drive".into(),
                    summary: "Planned removable USB mass-storage target for USB-booting hosts."
                        .into(),
                    arch: Arch::Any,
                    media_kind: MediaKind::UsbMassStorage,
                    support: TargetSupport::Planned,
                    min_capacity_bytes: RPI_MIN_SD_BYTES,
                    max_capacity_bytes: Some(MAX_REMOVABLE_BYTES),
                    required_sector_bytes: Some(STANDARD_SECTOR_BYTES),
                    supports_customization: true,
                },
                TargetProfile {
                    id: "xiao-rp2040-uf2".into(),
                    display_name: "Seeed XIAO RP2040 (UART Bridge UF2)".into(),
                    summary: "Planned UF2 mass-storage target for the HATOS bench UART bridge."
                        .into(),
                    arch: Arch::Thumbv6m,
                    media_kind: MediaKind::Uf2Volume,
                    support: TargetSupport::Planned,
                    min_capacity_bytes: 2 * 1024 * 1024,
                    max_capacity_bytes: Some(64 * 1024 * 1024),
                    required_sector_bytes: None,
                    supports_customization: false,
                },
            ],
        }
    }

    /// Return every target in registry order.
    #[must_use]
    pub fn all(&self) -> &[TargetProfile] {
        &self.targets
    }

    /// Return only targets that are implemented in this release.
    #[must_use]
    pub fn implemented(&self) -> Vec<&TargetProfile> {
        self.targets
            .iter()
            .filter(|target| target.is_implemented())
            .collect()
    }

    /// Look up a target profile by its identifier.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&TargetProfile> {
        self.targets.iter().find(|target| target.id == id)
    }
}
