//! Linux swap (SWAPSPACE2, version 1) on 4 KiB, little-endian systems.

use crate::{ProbeError, label_string, le32};
use alloc::string::String;

const SIGNATURE_OFFSET: usize = 4086;
const BAD_PAGE_OFFSET: usize = 1536;
const LABEL_OFFSET: usize = 1052;

/// The first page of a Linux swap area.
pub struct SwapHeader<'a> {
    /// The last usable page index before excluding any bad pages. Page zero is the header.
    pub last_page: u32,
    /// The identifier stored by the formatter.
    pub uuid: [u8; 16],
    label: &'a [u8],
    bad_pages: &'a [u8],
}

impl<'a> SwapHeader<'a> {
    /// Parse the signature, format version, and usable page geometry.
    ///
    /// # Errors
    /// Returns an error for an unsupported header or a bad-page table that
    /// lies outside the header, references page zero, or exceeds the swap area.
    pub fn parse(page: &'a [u8; 4096]) -> Result<Self, ProbeError> {
        if &page[SIGNATURE_OFFSET..] != b"SWAPSPACE2" {
            return Err(ProbeError::BadSignature(
                "swap: missing SWAPSPACE2 signature",
            ));
        }
        if le32(page, 1024) != 1 {
            return Err(ProbeError::BadSignature("swap: unsupported header version"));
        }
        let last_page = le32(page, 1028);
        let bad_count = le32(page, 1032) as usize;
        if last_page == 0 || bad_count > (SIGNATURE_OFFSET - BAD_PAGE_OFFSET) / 4 {
            return Err(ProbeError::Corrupt(
                "swap: invalid page count or bad-page table",
            ));
        }
        let mut uuid = [0; 16];
        uuid.copy_from_slice(&page[1036..LABEL_OFFSET]);
        let header = Self {
            last_page,
            uuid,
            label: &page[LABEL_OFFSET..LABEL_OFFSET + 16],
            bad_pages: &page[BAD_PAGE_OFFSET..BAD_PAGE_OFFSET + 4 * bad_count],
        };
        if header
            .bad_pages()
            .any(|number| number == 0 || number > last_page)
        {
            return Err(ProbeError::Corrupt("swap: invalid bad-page index"));
        }
        Ok(header)
    }

    /// Return the number of bytes the header and its declared pages need.
    #[must_use]
    pub fn length_bytes(&self) -> u64 {
        (u64::from(self.last_page) + 1) * 4096
    }

    /// Decode the volume label stored by the formatter.
    #[must_use]
    pub fn label(&self) -> String {
        label_string(self.label)
    }

    /// Enumerate the pages the formatter excluded from allocation.
    pub fn bad_pages(&self) -> impl Iterator<Item = u32> + '_ {
        self.bad_pages
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
    }
}

/// Read the volume label of a swap area from its first 4 KiB page.
///
/// # Errors
/// Returns the header validation error for malformed or unsupported headers.
pub fn swap_label(page: &[u8; 4096]) -> Result<String, ProbeError> {
    Ok(SwapHeader::parse(page)?.label())
}
