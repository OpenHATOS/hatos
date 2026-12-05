//! Swap slot ownership shared by the kernel pager and its host tests.

extern crate alloc;

use crate::abi::errno;
use alloc::vec::Vec;
pub use hatos_fsprobe::SwapHeader;

/// A swap page and its allocation identity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Slot {
    index: u32,
    generation: u32,
}

impl Slot {
    /// Page index within the swap partition.
    #[must_use]
    pub const fn index(self) -> u32 {
        self.index
    }
}

#[derive(Clone, Copy, Default)]
struct Entry {
    generation: u32,
    references: u32,
    pins: u32,
    reserved: bool,
}

/// Tracks mapped pages and in-flight I/O separately so a slot cannot be reused
/// while a previous reader can still access its contents.
pub struct SlotMap {
    entries: Vec<Entry>,
    cursor: usize,
    total: u32,
    used: u32,
}

impl SlotMap {
    /// Allocate the geometry from a validated on-disk header.
    ///
    /// # Errors
    /// Returns ENOMEM if the map cannot fit in memory, or EINVAL if it has no usable slots.
    pub fn new(header: &SwapHeader<'_>) -> Result<Self, i64> {
        let count = (header.last_page as usize)
            .checked_add(1)
            .ok_or(-errno::ENOMEM)?;
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(count)
            .map_err(|_| -errno::ENOMEM)?;
        entries.resize(count, Entry::default());
        entries[0].reserved = true;
        let mut total = header.last_page;
        for page in header.bad_pages() {
            let entry = &mut entries[page as usize];
            if !entry.reserved {
                entry.reserved = true;
                total -= 1;
            }
        }
        if total == 0 {
            return Err(-errno::EINVAL);
        }
        Ok(Self {
            entries,
            cursor: 1,
            total,
            used: 0,
        })
    }

    /// Reserve a slot and acquire its first reference.
    pub fn allocate(&mut self) -> Option<Slot> {
        if self.used == self.total {
            return None;
        }
        let len = self.entries.len();
        let index = (self.cursor..len).chain(1..self.cursor).find(|&index| {
            let entry = self.entries[index];
            !entry.reserved && entry.references == 0 && entry.pins == 0
        })?;
        let entry = &mut self.entries[index];
        entry.generation = entry.generation.wrapping_add(1);
        entry.references = 1;
        self.used += 1;
        self.cursor = index + 1;
        Some(Slot {
            index: u32::try_from(index).ok()?,
            generation: entry.generation,
        })
    }

    fn entry_mut(&mut self, slot: Slot) -> Option<&mut Entry> {
        let entry = self.entries.get_mut(slot.index as usize)?;
        (!entry.reserved && entry.generation == slot.generation).then_some(entry)
    }

    /// Acquire another reference to a mapped swap page.
    pub fn retain(&mut self, slot: Slot) -> bool {
        let Some(entry) = self.entry_mut(slot) else {
            return false;
        };
        if entry.references == 0 || entry.references == u32::MAX {
            return false;
        }
        entry.references += 1;
        true
    }

    /// Drop one mapped reference. Pins keep a slot occupied until I/O returns.
    pub fn release(&mut self, slot: Slot) {
        if let Some(entry) = self.entry_mut(slot)
            && entry.references != 0
        {
            entry.references -= 1;
            if entry.references == 0 && entry.pins == 0 {
                self.used -= 1;
            }
        }
    }

    /// Pin a currently mapped allocation for I/O.
    pub fn pin(&mut self, slot: Slot) -> bool {
        let Some(entry) = self.entry_mut(slot) else {
            return false;
        };
        if entry.references == 0 || entry.pins == u32::MAX {
            return false;
        }
        entry.pins += 1;
        true
    }

    /// Drop one I/O pin.
    pub fn unpin(&mut self, slot: Slot) {
        if let Some(entry) = self.entry_mut(slot)
            && entry.pins != 0
        {
            entry.pins -= 1;
            if entry.references == 0 && entry.pins == 0 {
                self.used -= 1;
            }
        }
    }

    /// Number of pages with references or I/O in flight.
    #[must_use]
    pub const fn used(&self) -> u32 {
        self.used
    }

    /// Capacity in pages, excluding the header and bad pages.
    #[must_use]
    pub const fn total(&self) -> u32 {
        self.total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_skip_bad_pages_and_cannot_be_reused_while_pinned() {
        let mut bytes = [0; 4096];
        bytes[4086..].copy_from_slice(b"SWAPSPACE2");
        bytes[1024..1028].copy_from_slice(&1_u32.to_le_bytes());
        bytes[1028..1032].copy_from_slice(&2_u32.to_le_bytes());
        bytes[1032..1036].copy_from_slice(&1_u32.to_le_bytes());
        bytes[1536..1540].copy_from_slice(&1_u32.to_le_bytes());
        let mut slots = SlotMap::new(&SwapHeader::parse(&bytes).unwrap())
            .ok()
            .unwrap();
        assert_eq!(slots.total(), 1);
        let slot = slots.allocate().unwrap();
        assert_eq!(slot.index(), 2);
        assert!(slots.retain(slot));
        assert!(slots.pin(slot));
        slots.release(slot);
        slots.release(slot);
        assert_eq!(slots.used(), 1);
        assert!(slots.allocate().is_none());
        slots.unpin(slot);
        assert_eq!(slots.used(), 0);
        let new = slots.allocate().unwrap();
        assert_eq!(slot.index(), new.index());
        assert_ne!(slot, new);
        assert!(!slots.pin(slot));
    }
}
