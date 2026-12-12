//! Validate the entire payload set before modifying the selected namespace.
use crate::{
    gpt::{self, Guid},
    layout::{Layout, Partition, SECTOR_SIZE},
};
use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Seek},
    os::unix::fs::FileExt,
    path::Path,
};

pub struct Images([File; 4]);

fn image(dir: &Path, name: &str) -> Result<File> {
    let mut file = File::open(dir.join(format!("{name}.gz")))?;
    let expected = fs::read_to_string(dir.join(format!("{name}.sha256")))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 128 * 1024];
    loop {
        let len = file.read(&mut buf)?;
        if len == 0 {
            break;
        }
        hash.update(&buf[..len]);
    }
    ensure!(
        expected.trim() == hex::encode(hash.finalize()),
        "{name} image checksum mismatch"
    );
    file.rewind()?;
    Ok(file)
}

impl Images {
    pub fn open(dir: &Path) -> Result<Self> {
        Ok(Self([
            image(dir, "esp")?,
            image(dir, "system-a")?,
            image(dir, "system-b")?,
            image(dir, "data")?,
        ]))
    }
    pub fn write(
        self,
        disk: &File,
        layout: &Layout,
        mut progress: impl FnMut(&str),
    ) -> Result<Guid> {
        let mut ids = [[0_u8; 16]; 5];
        File::open("/dev/urandom")?.read_exact(ids.as_flattened_mut())?;
        for id in &mut ids {
            id[7] = id[7] & 15 | 0x40;
            id[8] = id[8] & 63 | 0x80;
        }
        let [id, esp, a, b, data] = ids;
        let table = gpt::build(layout, &id, &[esp, a, b, data]);
        let mut buf = vec![0; 1024 * 1024];
        for (part, source) in layout.partitions.into_iter().zip(self.0) {
            progress(part.name);
            copy_partition(disk, part, GzDecoder::new(source), &mut buf)
                .with_context(|| format!("writing {}", part.name))?;
        }
        progress("partition table");
        write_table(disk, layout, &table)?;
        Ok(esp)
    }
}

fn write_table(disk: &File, layout: &Layout, table: &gpt::GptImage) -> Result<()> {
    let pieces: [(u64, &[u8]); 5] = [
        (layout.backup_entries_lba(), &table.entries),
        (layout.last_lba(), &table.backup_header),
        (2, &table.entries),
        (1, &table.primary_header),
        (0, &table.mbr),
    ];
    for (sector, data) in pieces {
        disk.write_all_at(data, sector * SECTOR_SIZE)?;
    }
    disk.sync_all()?;
    let mut check = vec![0; table.entries.len()];
    for (sector, data) in pieces {
        disk.read_exact_at(&mut check[..data.len()], sector * SECTOR_SIZE)?;
        ensure!(
            &check[..data.len()] == data,
            "GPT verification failed at sector {sector}"
        );
    }
    Ok(())
}

fn copy_partition(
    disk: &File,
    part: Partition,
    mut source: impl Read,
    buf: &mut [u8],
) -> Result<()> {
    let mut offset = 0;
    while offset < part.bytes() {
        let count = buf
            .len()
            .min(usize::try_from(part.bytes() - offset).unwrap_or(usize::MAX));
        source.read_exact(&mut buf[..count])?;
        disk.write_all_at(&buf[..count], part.offset() + offset)?;
        offset += count as u64;
    }
    ensure!(source.read(&mut [0])? == 0, "image exceeds partition");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::{self, Write};
    #[test]
    fn rejects_truncated_or_oversized_images_without_touching_adjacent_data() {
        let disk = tempfile::tempfile().unwrap();
        let part = Partition {
            name: "test",
            start_lba: 2,
            sectors: 1,
        };
        disk.write_all_at(&[5; 2048], 0).unwrap();
        for len in [511, 513] {
            assert!(copy_partition(&disk, part, &vec![2; len][..], &mut [0; 128]).is_err());
        }
        let mut buf = [0; 2048];
        disk.read_exact_at(&mut buf, 0).unwrap();
        assert_eq!(&buf[..1024], &[5; 1024]);
        assert_eq!(&buf[1536..], &[5; 512]);
    }
    #[test]
    fn writes_distinct_slots_and_secondary_table_from_checked_images() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let disk = tempfile::tempfile()?;
        let mut layout = Layout::from_disk_sectors(30_000_000).unwrap();
        for (i, name) in ["esp", "system-a", "system-b", "data"].iter().enumerate() {
            layout.partitions[i].sectors = 1;
            let mut zip = GzEncoder::new(Vec::new(), Compression::fast());
            zip.write_all(&[u8::try_from(i + 1).unwrap(); 512])?;
            let data = zip.finish()?;
            fs::write(dir.path().join(format!("{name}.gz")), &data)?;
            fs::write(
                dir.path().join(format!("{name}.sha256")),
                hex::encode(Sha256::digest(&data)),
            )?;
        }
        let esp = Images::open(dir.path())
            .unwrap()
            .write(&disk, &layout, |_| {})
            .unwrap();
        let mut read = [0; 512];
        disk.read_exact_at(&mut read, 1024)?;
        assert_eq!(&read[16..32], &esp);
        disk.read_exact_at(&mut read, layout.last_lba() * 512)?;
        assert_eq!(&read[..8], b"EFI PART");
        for (part, value) in layout.partitions.iter().zip(1..=4) {
            disk.read_exact_at(&mut read, part.offset())?;
            assert_eq!(read, [value; 512]);
        }
        fs::write(dir.path().join("data.gz"), b"damaged")?;
        assert!(Images::open(dir.path()).is_err());
        Ok(())
    }
}
