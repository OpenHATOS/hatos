//! UEFI global variables via Linux efivarfs. Use a short-form GPT device path.
use crate::{gpt::Guid, layout::Partition};
use anyhow::{Result, ensure};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

const GLOBAL: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
const ATTRIBUTES: [u8; 4] = 7_u32.to_le_bytes(); // NV | BOOTSERVICE_ACCESS | RUNTIME_ACCESS

fn wide(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn load_option(esp: Partition, guid: Guid) -> Vec<u8> {
    let mut path = vec![4, 1, 42, 0]; // MEDIA_HARDDRIVE_DP
    path.extend(1_u32.to_le_bytes());
    path.extend(esp.start_lba.to_le_bytes());
    path.extend(esp.sectors.to_le_bytes());
    path.extend(guid);
    path.extend([2, 2]); // GPT, GUID signature
    let file = wide(r"\EFI\BOOT\BOOTX64.EFI");
    path.extend([4, 4]); // MEDIA_FILEPATH_DP
    path.extend(u16::try_from(file.len() + 4).unwrap().to_le_bytes());
    path.extend(file);
    path.extend([0x7f, 0xff, 4, 0]);
    let mut option = ATTRIBUTES.to_vec();
    option.extend(1_u32.to_le_bytes()); // LOAD_OPTION_ACTIVE
    option.extend(u16::try_from(path.len()).unwrap().to_le_bytes());
    option.extend(wide("HATOS"));
    option.extend(path);
    option
}

pub struct Registration {
    entry: PathBuf,
    order: PathBuf,
    previous: Vec<u8>,
    pub number: u16,
}

impl Registration {
    pub fn prepare(dir: &Path) -> Result<Self> {
        let order = dir.join(format!("BootOrder-{GLOBAL}"));
        let previous = match fs::read(&order) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => ATTRIBUTES.to_vec(),
            result => result?,
        };
        ensure!(
            previous.starts_with(&ATTRIBUTES) && previous.len().is_multiple_of(2),
            "invalid EFI BootOrder"
        );
        for number in 0..=u16::MAX {
            let entry = dir.join(format!("Boot{number:04X}-{GLOBAL}"));
            if !entry.try_exists()?
                && !previous[4..]
                    .as_chunks::<2>()
                    .0
                    .contains(&number.to_le_bytes())
            {
                return Ok(Self {
                    entry,
                    order,
                    previous,
                    number,
                });
            }
        }
        anyhow::bail!("no free Boot#### variable")
    }

    pub fn register(&self, esp: Partition, guid: Guid) -> Result<()> {
        let entry = load_option(esp, guid);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.entry)?
            .write_all(&entry)?;
        ensure!(
            fs::read(&self.entry)? == entry,
            "EFI entry readback mismatch"
        );
        let mut order = ATTRIBUTES.to_vec();
        order.extend(self.number.to_le_bytes());
        order.extend(&self.previous[4..]);
        fs::write(&self.order, &order)?;
        ensure!(
            fs::read(&self.order)? == order,
            "EFI order readback mismatch"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Layout;
    #[test]
    fn adds_gpt_entry_without_replacing_existing_boot_choices() {
        let dir = tempfile::tempdir().unwrap();
        let order = dir.path().join(format!("BootOrder-{GLOBAL}"));
        fs::write(&order, [7, 0, 0, 0, 1, 0, 4, 0]).unwrap();
        let reserved = dir.path().join(format!("Boot0000-{GLOBAL}"));
        fs::write(&reserved, b"other").unwrap();
        let reg = Registration::prepare(dir.path()).unwrap();
        let esp = Layout::from_disk_sectors(30_000_000).unwrap().partitions[0];
        reg.register(esp, [17; 16]).unwrap();
        assert_eq!(fs::read(&reserved).unwrap(), b"other");
        assert_eq!(fs::read(&order).unwrap(), [7, 0, 0, 0, 2, 0, 1, 0, 4, 0]);
        let entry = fs::read(&reg.entry).unwrap();
        assert_eq!(&entry[..8], &[7, 0, 0, 0, 1, 0, 0, 0]);
        let path = &entry[22..];
        assert_eq!(
            usize::from(u16::from_le_bytes([entry[8], entry[9]])),
            path.len()
        );
        assert_eq!(&path[..8], &[4, 1, 42, 0, 1, 0, 0, 0]);
        assert_eq!(&path[24..40], &[17; 16]);
        assert_eq!(&path[46..path.len() - 4], wide(r"\EFI\BOOT\BOOTX64.EFI"));
        assert!(reg.register(esp, [18; 16]).is_err());
    }
    #[test]
    fn refuses_corrupt_order() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Registration::prepare(dir.path()).unwrap().number, 0);
        fs::write(
            dir.path().join(format!("BootOrder-{GLOBAL}")),
            [7, 0, 0, 0, 1],
        )
        .unwrap();
        assert!(Registration::prepare(dir.path()).is_err());
    }
}
