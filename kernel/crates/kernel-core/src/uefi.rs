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

/// `SizeOfImage` from the PE32+ headers at the start of a loaded image.
///
/// The x86-64 panic handler uses it to bound kernel code addresses. Returns
/// `None` unless `headers` holds an `MZ` stub, a `PE\0\0` signature and a
/// PE32+ optional header (magic `0x20b`) that covers the field.
#[must_use]
pub fn pe_image_size(headers: &[u8]) -> Option<u32> {
    let word = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(
            headers.get(at..at.checked_add(4)?)?.try_into().ok()?,
        ))
    };
    if headers.get(..2)? != b"MZ" {
        return None;
    }
    let pe = usize::try_from(word(0x3c)?).ok()?;
    let optional = pe.checked_add(24)?;
    if headers.get(pe..optional.checked_sub(20)?)? != b"PE\0\0"
        || headers.get(optional..optional + 2)? != [0x0b, 0x02]
    {
        return None;
    }
    word(optional + 56)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pe_headers(e_lfanew: u32, magic: u16, size: u32) -> Vec<u8> {
        let mut h = vec![0u8; 0x200];
        h[..2].copy_from_slice(b"MZ");
        h[0x3c..0x40].copy_from_slice(&e_lfanew.to_le_bytes());
        let pe = e_lfanew as usize;
        h[pe..pe + 4].copy_from_slice(b"PE\0\0");
        h[pe + 24..pe + 26].copy_from_slice(&magic.to_le_bytes());
        h[pe + 24 + 56..pe + 24 + 60].copy_from_slice(&size.to_le_bytes());
        h
    }

    #[test]
    fn pe_image_size_reads_pe32_plus_only() {
        assert_eq!(
            pe_image_size(&pe_headers(0x80, 0x20b, 0x12_3000)),
            Some(0x12_3000)
        );
        assert_eq!(pe_image_size(&pe_headers(0x80, 0x10b, 0x1000)), None);
        let mut bad_mz = pe_headers(0x80, 0x20b, 0x1000);
        bad_mz[0] = b'X';
        assert_eq!(pe_image_size(&bad_mz), None);
        let mut bad_sig = pe_headers(0x80, 0x20b, 0x1000);
        bad_sig[0x82] = b'X';
        assert_eq!(pe_image_size(&bad_sig), None);
        // e_lfanew past the end, or too close to it for the field.
        assert_eq!(
            pe_image_size(&pe_headers(0x80, 0x20b, 1)[..0x80 + 70]),
            None
        );
        let mut far = pe_headers(0x80, 0x20b, 1);
        far[0x3c..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(pe_image_size(&far), None);
        assert_eq!(pe_image_size(b"M"), None);
    }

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
