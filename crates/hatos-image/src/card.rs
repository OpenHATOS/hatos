//! Physical media checks shared by the read-only plan and the guarded writer.

use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

use crate::{
    card_fingerprint::{CardFingerprint, InitialFingerprint},
    card_sys::{self, BlockInfo, DeviceNumber, SysDisk, Transport},
    mbr::{self, IMAGE_BYTES, SECTOR},
};

/// A fingerprint matched against the live device behind the caller's fd.
#[derive(Debug)]
pub struct InspectedCard {
    /// Approved by-id name, without the directory prefix.
    pub name: String,
    /// Geometry and disk sequence from the file descriptor.
    pub block: BlockInfo,
    /// The disk and its current partition topology.
    pub disk: SysDisk,
    /// The exact current on-disk fingerprint.
    pub fingerprint: CardFingerprint,
}

impl InspectedCard {
    /// Check identity, device type, and geometry before issuing an approval
    /// token or permitting a write. The caller controls how it opens the fd.
    ///
    /// # Errors
    /// Returns an error if any required identity or geometry check fails.
    pub fn inspect(link: &Path, file: &File, allow_loop: bool) -> io::Result<Self> {
        let (name, loop_fixture) = card_sys::card_name(link, allow_loop)?;
        let name = name.to_owned();
        let block = card_sys::block_info(file)?;
        if card_sys::path_device(link, loop_fixture)? != block.device {
            return Err(crate::invalid("device changed after opening"));
        }
        let disk = card_sys::sys_disk(block.device)?;
        if disk.disk_sequence != block.disk_sequence {
            return Err(crate::invalid("device changed after opening"));
        }
        if loop_fixture {
            card_sys::check_loop_backing(&disk.path)?;
        } else if !disk.removable
            || !matches!(disk.transport, Some(Transport::Usb | Transport::Mmc))
        {
            return Err(crate::invalid("expected a removable USB or MMC disk"));
        }
        let minimum = mbr::layout(IMAGE_BYTES)?[3].end();
        if !(minimum..=(1_u64 << 41)).contains(&block.size_bytes) {
            return Err(crate::invalid(format!(
                "card size {} is outside the supported range",
                block.size_bytes
            )));
        }
        if u64::from(block.logical_block) != SECTOR {
            return Err(crate::invalid("expected logical sectors of 512 bytes"));
        }
        let fingerprint =
            CardFingerprint::read(&mut &*file, block.size_bytes, block.logical_block)?;
        if !loop_fixture && fingerprint.parts.is_empty() {
            return Err(crate::invalid(
                "a physical card must have an approved partition fingerprint",
            ));
        }
        Ok(Self {
            name,
            block,
            disk,
            fingerprint,
        })
    }

    /// Identify this reader and disk attachment. Callers may expose it only
    /// after the fingerprint and use checks have passed.
    #[must_use]
    pub fn token(&self) -> String {
        format!(
            "{}:{}:{}",
            self.name, self.block.disk_sequence, self.block.size_bytes
        )
    }

    /// Find all the disk's visible mounts and swap users by device number.
    #[must_use]
    pub fn usage(
        &self,
        mounts: &[(DeviceNumber, PathBuf)],
        swaps: &[DeviceNumber],
    ) -> Vec<CardUse> {
        live_uses(self.block.device, &self.disk, mounts, swaps)
    }

    /// Check the first-flash fingerprint and reject active kernel consumers.
    ///
    /// # Errors
    /// Returns the fingerprint mismatch first, then lists mounts and swap,
    /// or rejects a device with kernel holders or hosting system filesystems.
    pub fn check_initial(&self, expected: &InitialFingerprint) -> io::Result<()> {
        expected.check(&self.fingerprint)?;
        self.check_unused()
    }

    /// Recheck live kernel usage after the caller verifies the fingerprint.
    ///
    /// # Errors
    /// Returns an error if the disk is busy or checks cannot be completed.
    pub fn check_unused(&self) -> io::Result<()> {
        let mounts = card_sys::mounts()?;
        let swaps = card_sys::swaps()?;
        let uses = self.usage(&mounts, &swaps);
        if !uses.is_empty() {
            let mounted = uses.iter().map(ToString::to_string).collect::<Vec<_>>();
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                format!(
                    "{}\nAsk the owner to release the listed mounts or swap before retrying.",
                    mounted.join("\n"),
                ),
            ));
        }
        if !self.disk.holders.is_empty() {
            return Err(crate::invalid("the disk or a partition has kernel holders"));
        }
        if card_sys::root_disks(&mounts)?.contains(&self.block.device) {
            return Err(crate::invalid("disk backs a host system filesystem"));
        }
        Ok(())
    }
}

pub(crate) fn live_uses(
    disk_device: DeviceNumber,
    disk: &SysDisk,
    mounts: &[(DeviceNumber, PathBuf)],
    swaps: &[DeviceNumber],
) -> Vec<CardUse> {
    let contains =
        |device| device == disk_device || disk.partitions.iter().any(|(_, part)| *part == device);
    let mut uses: Vec<_> = mounts
        .iter()
        .filter(|(device, _)| contains(*device))
        .map(|(device, point)| CardUse::Mount(*device, point.clone()))
        .collect();
    uses.extend(
        swaps
            .iter()
            .filter(|device| contains(**device))
            .copied()
            .map(CardUse::Swap),
    );
    uses
}

/// A mount or swap user of the card, resolved by block-device number.
#[derive(Debug, PartialEq, Eq)]
pub enum CardUse {
    /// A mount of the card or one of its partitions.
    Mount(DeviceNumber, PathBuf),
    /// Active swap on the card or one of its partitions.
    Swap(DeviceNumber),
}

impl std::fmt::Display for CardUse {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Mount(device, point) => write!(fmt, "{device} is mounted at {}", point.display()),
            Self::Swap(device) => write!(fmt, "{device} is active swap"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_whole_disk_and_partition_use_by_device_number() {
        let disk = DeviceNumber(8, 32);
        let part = DeviceNumber(8, 33);
        let card = InspectedCard {
            name: "usb-reader-0:1".into(),
            block: BlockInfo {
                device: disk,
                disk_sequence: 141,
                size_bytes: 31_914_983_424,
                logical_block: 512,
            },
            disk: SysDisk {
                path: "/sys/block/sdc".into(),
                disk_sequence: 141,
                removable: true,
                transport: Some(Transport::Usb),
                partitions: vec![(1, part)],
                holders: vec![],
            },
            fingerprint: CardFingerprint {
                size_bytes: 31_914_983_424,
                logical_block: 512,
                disk_id: None,
                parts: vec![],
            },
        };
        assert_eq!(card.token(), "usb-reader-0:1:141:31914983424");
        assert_eq!(
            card.usage(
                &[
                    (part, "/run/media/HATOS".into()),
                    (DeviceNumber(8, 17), "/".into())
                ],
                &[disk, DeviceNumber(8, 18)],
            ),
            [
                CardUse::Mount(part, "/run/media/HATOS".into()),
                CardUse::Swap(disk)
            ]
        );
    }
}
