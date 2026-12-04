//! Swap header construction for p3.

/// A version-1 swap header page for an area of `bytes`.
///
/// `last_page` is the index of the last usable page (`bytes / 4096 - 1`), the
/// label sits at 1052 and `SWAPSPACE2` at 4086.
#[must_use]
pub fn swap_header(bytes: u64, label: &str, uuid: [u8; 16]) -> [u8; 4096] {
    let mut page = [0_u8; 4096];
    page[1024..1028].copy_from_slice(&1_u32.to_le_bytes());
    let last_page = u32::try_from((bytes / 4096).saturating_sub(1)).unwrap_or(u32::MAX);
    page[1028..1032].copy_from_slice(&last_page.to_le_bytes());
    page[1036..1052].copy_from_slice(&uuid);
    let label = label.as_bytes();
    let n = label.len().min(15);
    page[1052..1052 + n].copy_from_slice(&label[..n]);
    page[4086..].copy_from_slice(b"SWAPSPACE2");
    page
}
