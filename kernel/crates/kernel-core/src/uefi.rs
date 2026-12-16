//! Firmware configuration table selection for the 64-bit UEFI boot path.

use core::num::NonZeroU64;

/// `EFI_CONFIGURATION_TABLE` on a 64-bit platform. The address is opaque:
/// never follow a vendor pointer just to identify its table.
#[repr(C)]
pub struct ConfigurationTable {
    /// `EFI_GUID` bytes in memory (the first three fields are little endian).
    pub guid: [u8; 16],
    /// Physical address supplied by the firmware.
    pub address: u64,
}

// ACPI 6.5 §5.2.5.2, Finding the RSDP on UEFI Enabled Systems.
const ACPI_20: [u8; 16] = [
    0x71, 0xe8, 0x68, 0x88, 0xf1, 0xe4, 0xd3, 0x11, 0xbc, 0x22, 0x00, 0x80, 0xc7, 0x3c, 0x88, 0x81,
];
const ACPI_10: [u8; 16] = [
    0x30, 0x2d, 0x9d, 0xeb, 0x88, 0x2d, 0xd3, 0x11, 0x9a, 0x16, 0x00, 0x90, 0x27, 0x3f, 0xc1, 0x4d,
];

/// Prefer an ACPI 2.0+ root pointer regardless of firmware enumeration order.
#[must_use]
pub fn rsdp_address(tables: &[ConfigurationTable]) -> Option<NonZeroU64> {
    [ACPI_20, ACPI_10].iter().find_map(|guid| {
        tables
            .iter()
            .filter(|table| table.guid == *guid)
            .find_map(|table| NonZeroU64::new(table.address))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY: ConfigurationTable = ConfigurationTable {
        guid: ACPI_10,
        address: 0x8000,
    };
    const MODERN: ConfigurationTable = ConfigurationTable {
        guid: ACPI_20,
        address: 0x1_0000_1000,
    };
    const NULL: ConfigurationTable = ConfigurationTable {
        guid: ACPI_20,
        address: 0,
    };

    #[test]
    fn prefers_modern_in_either_order_without_truncating() {
        assert_eq!(size_of::<ConfigurationTable>(), 24);
        for tables in [[LEGACY, MODERN], [MODERN, LEGACY], [NULL, MODERN]] {
            assert_eq!(rsdp_address(&tables), NonZeroU64::new(MODERN.address));
        }
    }

    #[test]
    fn accepts_legacy_and_skips_absent_or_unrelated_entries() {
        assert_eq!(
            rsdp_address(&[NULL, LEGACY]),
            NonZeroU64::new(LEGACY.address)
        );
        assert_eq!(rsdp_address(&[]), None);
        let other = ConfigurationTable {
            guid: [0; 16],
            address: 1,
        };
        assert_eq!(rsdp_address(&[other, NULL]), None);
    }
}
