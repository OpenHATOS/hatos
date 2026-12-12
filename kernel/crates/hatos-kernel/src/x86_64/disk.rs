//! `VirtIO` and `NVMe` block devices, including bounded views of the
//! installed system and data partitions.

use alloc::{rc::Rc, vec, vec::Vec};
use core::cell::RefCell;
use kernel_core::block::{BlockDevice, SECTOR_SIZE};

/// Linux filesystem partition type (0FC63DAF-8483-4772-8E79-3D69D8477DE4),
/// the type the installer gives the data partition.
const DATA_TYPE_GUID: [u8; 16] = [
    0xaf, 0x3d, 0xf6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4,
];
/// The data partition's GPT name, "hatos-data", as UTF-16LE code units.
const DATA_NAME: &[u8] = b"h\0a\0t\0o\0s\0-\0d\0a\0t\0a\0\0\0";

#[derive(Clone, Copy)]
struct Partition {
    first: u64,
    sectors: u64,
    #[cfg(feature = "x86-installed")]
    active: bool,
}

struct Table {
    bytes: Vec<u8>,
    size: usize,
    first: u64,
    last: u64,
}

impl Table {
    fn partition(&self, name: &[u8]) -> Option<Partition> {
        let mut matches = self.bytes.chunks_exact(self.size).filter(|entry| {
            entry[..16] == DATA_TYPE_GUID && entry.get(56..56 + name.len()) == Some(name)
        });
        let entry = matches.next()?;
        let first = le64(entry, 32)?;
        let last = le64(entry, 40)?;
        if matches.next().is_some() || first < self.first || last > self.last || last < first {
            return None;
        }
        Some(Partition {
            first,
            sectors: last - first + 1,
            #[cfg(feature = "x86-installed")]
            active: le64(entry, 48)? & (1 << 48) != 0,
        })
    }
}

pub(super) enum Device {
    Virtio(super::virtio_block::Device),
    #[cfg(feature = "x86-hardware")]
    Nvme(super::nvme::Device),
    /// A GPT partition within another device.
    Partition {
        inner: Rc<RefCell<Self>>,
        first: u64,
        sectors: u64,
        read_only: bool,
    },
}

fn le32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn le64(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(offset..offset + 8)?.try_into().ok()?,
    ))
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

impl Device {
    /// Finds the `hatos-data` GPT partition and returns it as an offset view.
    ///
    /// The header and entry array checksums are verified, so a disk without a
    /// readable GPT, or with a damaged table, is not mounted.
    pub(super) fn data_partition(mut self) -> Option<Self> {
        let data = self.table()?.partition(DATA_NAME)?;
        let read_only = self.read_only();
        Some(Self::partition(
            Rc::new(RefCell::new(self)),
            data,
            read_only,
        ))
    }

    fn partition(inner: Rc<RefCell<Self>>, part: Partition, read_only: bool) -> Self {
        Self::Partition {
            inner,
            first: part.first,
            sectors: part.sectors,
            read_only,
        }
    }

    /// Share a single `NVMe` queue between a read-only root and writable data.
    #[cfg(feature = "x86-installed")]
    pub(super) fn installed(mut self) -> Option<(Self, Self, &'static str)> {
        let table = self.table()?;
        let a = table.partition(b"h\0a\0t\0o\0s\0-\0s\0y\0s\0t\0e\0m\0-\0a\0\0\0")?;
        let b = table.partition(b"h\0a\0t\0o\0s\0-\0s\0y\0s\0t\0e\0m\0-\0b\0\0\0")?;
        let data = table.partition(DATA_NAME)?;
        if self.read_only()
            || a.active == b.active
            || a.first + a.sectors > b.first
            || b.first + b.sectors > data.first
        {
            return None;
        }
        let (slot, label) = if a.active {
            (a, "hatos-system-a")
        } else {
            (b, "hatos-system-b")
        };
        let disk = Rc::new(RefCell::new(self));
        Some((
            Self::partition(Rc::clone(&disk), slot, true),
            Self::partition(disk, data, false),
            label,
        ))
    }

    fn table(&mut self) -> Option<Table> {
        let mut header = [0_u8; SECTOR_SIZE];
        self.read_sector(1, &mut header).ok()?;
        if &header[..8] != b"EFI PART" {
            return None;
        }
        let header_size = usize::try_from(le32(&header, 12)?).ok()?;
        if !(92..=SECTOR_SIZE).contains(&header_size) {
            return None;
        }
        let stored = le32(&header, 16)?;
        let mut without_crc = header;
        without_crc[16..20].fill(0);
        if crc32(&without_crc[..header_size]) != stored {
            return None;
        }
        let entries_lba = le64(&header, 72)?;
        let count = usize::try_from(le32(&header, 80)?).ok()?;
        let entry_size = usize::try_from(le32(&header, 84)?).ok()?;
        let stored = le32(&header, 88)?;
        if count == 0
            || count > 4096
            || !(128..=4096).contains(&entry_size)
            || !entry_size.is_power_of_two()
        {
            return None;
        }
        let bytes = count.checked_mul(entry_size)?;
        let sectors = bytes.div_ceil(SECTOR_SIZE);
        let first = le64(&header, 40)?;
        let last = le64(&header, 48)?;
        if entries_lba < 2
            || entries_lba.checked_add(sectors as u64)? > first
            || first > last
            || last >= self.sector_count()
        {
            return None;
        }
        let mut entries = vec![0_u8; sectors * SECTOR_SIZE];
        for (index, chunk) in entries
            .as_chunks_mut::<SECTOR_SIZE>()
            .0
            .iter_mut()
            .enumerate()
        {
            let lba = u32::try_from(entries_lba + index as u64).ok()?;
            self.read_sector(lba, chunk).ok()?;
        }
        if crc32(&entries[..bytes]) != stored {
            return None;
        }
        entries.truncate(bytes);
        Some(Table {
            bytes: entries,
            size: entry_size,
            first,
            last,
        })
    }

    /// The device's read-only flag, as its mount options see it.
    pub(super) fn read_only(&self) -> bool {
        match self {
            Self::Virtio(device) => device.read_only(),
            #[cfg(feature = "x86-hardware")]
            Self::Nvme(device) => device.read_only(),
            Self::Partition { read_only, .. } => *read_only,
        }
    }

    /// The mount source name reported by `statfs`.
    pub(super) fn source(&self) -> &'static str {
        match self {
            Self::Virtio(_) => "virtio-block",
            #[cfg(feature = "x86-hardware")]
            Self::Nvme(_) => "nvme",
            Self::Partition { inner, .. } => inner.borrow().source(),
        }
    }
}

fn translate(first: u64, sectors: u64, lba: u32) -> Result<u32, i64> {
    if u64::from(lba) >= sectors {
        return Err(-kernel_core::abi::errno::EINVAL);
    }
    u32::try_from(first + u64::from(lba)).map_err(|_| -kernel_core::abi::errno::EINVAL)
}

impl BlockDevice for Device {
    fn read_only(&self) -> bool {
        Device::read_only(self)
    }

    fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        match self {
            Self::Virtio(device) => device.read_sector(lba, buf),
            #[cfg(feature = "x86-hardware")]
            Self::Nvme(device) => device.read_sector(lba, buf),
            Self::Partition {
                inner,
                first,
                sectors,
                ..
            } => inner
                .borrow_mut()
                .read_sector(translate(*first, *sectors, lba)?, buf),
        }
    }

    fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        match self {
            Self::Virtio(device) => device.write_sector(lba, buf),
            #[cfg(feature = "x86-hardware")]
            Self::Nvme(device) => device.write_sector(lba, buf),
            Self::Partition {
                read_only: true, ..
            } => Err(-kernel_core::abi::errno::EROFS),
            Self::Partition {
                inner,
                first,
                sectors,
                ..
            } => inner
                .borrow_mut()
                .write_sector(translate(*first, *sectors, lba)?, buf),
        }
    }

    fn flush(&mut self) -> Result<(), i64> {
        match self {
            Self::Virtio(device) => device.flush(),
            #[cfg(feature = "x86-hardware")]
            Self::Nvme(device) => device.flush(),
            Self::Partition { inner, .. } => inner.borrow_mut().flush(),
        }
    }

    fn sector_count(&self) -> u64 {
        match self {
            Self::Virtio(device) => device.sector_count(),
            #[cfg(feature = "x86-hardware")]
            Self::Nvme(device) => device.sector_count(),
            Self::Partition { sectors, .. } => *sectors,
        }
    }
}
