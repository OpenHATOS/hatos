//! One MiB alignment, a FAT ESP, two replaceable system slots and persistent data.
use anyhow::{Result, ensure};

pub const SECTOR_SIZE: u64 = 512;
const MIB: u64 = 2048;
const GPT_ENTRIES: u64 = 32;

#[derive(Clone, Copy, Debug)]
pub struct Partition {
    pub name: &'static str,
    pub start_lba: u64,
    pub sectors: u64,
}

impl Partition {
    pub fn bytes(self) -> u64 {
        self.sectors * SECTOR_SIZE
    }
    pub fn offset(self) -> u64 {
        self.start_lba * SECTOR_SIZE
    }
}

#[derive(Debug)]
pub struct Layout {
    pub disk_sectors: u64,
    pub partitions: [Partition; 4],
}

impl Layout {
    pub fn from_disk_sectors(disk_sectors: u64) -> Result<Self> {
        let mut next = MIB;
        let mut partition = |name, mib| {
            let start_lba = next;
            let sectors = mib * MIB;
            next += sectors;
            Partition {
                name,
                start_lba,
                sectors,
            }
        };
        let partitions = [
            partition("HATOS-ESP", 1024),
            partition("hatos-system-a", 1024),
            partition("hatos-system-b", 1024),
            partition("hatos-data", 8192),
        ];
        ensure!(
            disk_sectors <= u64::MAX / SECTOR_SIZE,
            "disk size overflows"
        );
        ensure!(
            disk_sectors > next + GPT_ENTRIES,
            "disk too small: need at least {} sectors",
            next + GPT_ENTRIES + 1
        );
        Ok(Self {
            disk_sectors,
            partitions,
        })
    }
    pub fn last_lba(&self) -> u64 {
        self.disk_sectors - 1
    }
    pub fn backup_entries_lba(&self) -> u64 {
        self.last_lba() - GPT_ENTRIES
    }
    pub fn last_usable_lba(&self) -> u64 {
        self.backup_entries_lba() - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_one_sector_overlap_with_backup_gpt() {
        let end = 2048 + 11 * 2_097_152;
        assert!(Layout::from_disk_sectors(end + 32).is_err());
        let layout = Layout::from_disk_sectors(end + 33).unwrap();
        assert_eq!(layout.last_usable_lba(), end - 1);
        assert_eq!(
            layout.partitions[3].start_lba + layout.partitions[3].sectors,
            end
        );
        assert!(Layout::from_disk_sectors(u64::MAX).is_err());
    }
}
