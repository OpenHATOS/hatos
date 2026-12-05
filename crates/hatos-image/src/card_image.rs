//! Prepare and verify the bytes written to a physical HATOS card.

use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::FileExt,
    path::Path,
    process::Command,
};

use crate::{
    card_fingerprint::{CardFingerprint, FsFingerprint},
    card_sys,
    fat::read_fat_file,
    lock::{ImageLock, lock_image},
    mbr::{self, IMAGE_BYTES, Partition},
    probe::{VolumeState, check_data_identity, probe_data, read_generation},
    sparse::data_extents,
};

const CHUNK: usize = 4 * 1024 * 1024;
const DISK_ID: std::ops::Range<usize> = 0x1b8..0x1bc;

/// A locked, verified source image and its physical copy boundary.
pub(crate) struct CardImage {
    lock: ImageLock,
    mbr: [u8; 512],
    parts: [Partition; 4],
    pub(crate) generation: String,
    fingerprint: CardFingerprint,
}

impl CardImage {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let lock = lock_image(path)?;
        let file = lock.file();
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() != IMAGE_BYTES {
            return Err(crate::invalid(
                "expected the 32 GiB image from just sd-image-pi",
            ));
        }
        let mut mbr = [0; 512];
        file.read_exact_at(&mut mbr, 0)?;
        let parts = mbr::layout(IMAGE_BYTES)?;
        if mbr::decode_mbr(&mbr) != Some(parts) {
            return Err(crate::invalid(
                "source image's partition table differs from the HATOS layout",
            ));
        }

        let boot = &parts[0];
        let read_boot = |name: &str| {
            let result = read_fat_file(file, boot.offset(), boot.len(), name);
            result
                .and_then(|bytes| {
                    if bytes.is_empty() {
                        return Err(crate::invalid("empty boot file"));
                    }
                    Ok(bytes)
                })
                .map_err(|error| {
                    crate::invalid(format!(
                        "source boot file {name}: {error}; run just sd-image-pi"
                    ))
                })
        };
        for name in [
            "bootcode.bin",
            "start.elf",
            "fixup.dat",
            "bcm2710-rpi-3-b.dtb",
            "overlays/disable-bt.dtbo",
            "config.txt",
        ] {
            read_boot(name)?;
        }
        let chainloader = read_boot("kernel8.img")?
            .windows(14)
            .any(|bytes| bytes == b"HATOS-UARTBOOT");
        let cmdline = read_boot("cmdline.txt")?;
        let cmdline = std::str::from_utf8(&cmdline).map_err(io::Error::other)?;
        let generation = read_generation(file, boot)?;
        let tokens: Vec<_> = cmdline.split_whitespace().collect();
        let has_root = tokens.contains(&"hatos.root=LABEL=hatos-root");
        let has_any_root = tokens.iter().any(|token| token.starts_with("hatos.root="));
        if (!chainloader && !has_root)
            || (has_any_root
                && (!has_root
                    || !tokens.contains(&format!("hatos.generation={generation}").as_str())))
            || tokens.iter().any(|token| {
                matches!(
                    token.split('=').next(),
                    Some("hatos.disposable_vm" | "hatos.ext4.defer_checkpoint")
                )
            })
        {
            return Err(crate::invalid(
                "invalid Pi cmdline.txt; run just sd-image-pi",
            ));
        }
        let fingerprint = CardFingerprint::read(&mut file.try_clone()?, IMAGE_BYTES, 512)?;
        check_labels(&fingerprint)?;
        check_volumes(file, &parts)?;
        Ok(Self {
            lock,
            mbr,
            parts,
            generation,
            fingerprint,
        })
    }

    pub(crate) fn end(&self) -> u64 {
        self.parts[3].end()
    }

    pub(crate) fn check_tools() -> io::Result<()> {
        for tool in ["fsck.vfat", "e2fsck", "udevadm"] {
            let status = Command::new(tool)
                .arg(if tool == "fsck.vfat" { "--help" } else { "-V" })
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            status.map_err(|error| io::Error::other(format!("cannot run {tool}: {error}")))?;
        }
        Ok(())
    }

    pub(crate) fn write(
        &self,
        destination: &File,
        target_id: Option<u32>,
        loop_fixture: bool,
        progress: &mut dyn Write,
    ) -> io::Result<u32> {
        let old_id = self.fingerprint.disk_id;
        let mut bytes = [0; 4];
        let mut random = File::open("/dev/urandom")?;
        let disk_id = loop {
            random.read_exact(&mut bytes)?;
            let id = u32::from_le_bytes(bytes);
            if id != 0 && Some(id) != old_id && Some(id) != target_id {
                break id;
            }
        };
        let mut mbr = self.mbr;
        mbr[DISK_ID].copy_from_slice(&bytes);
        // Resolve sparse ranges before the first write.
        let extents = data_extents(self.lock.file(), 512, self.end())?
            .into_iter()
            .map(|(start, stop)| (start / 512 * 512, stop.div_ceil(512) * 512))
            .collect();
        destination.write_all_at(&mbr, 0)?;
        write_ranges(
            self.lock.file(),
            destination,
            self.end(),
            extents,
            loop_fixture,
            progress,
        )?;
        Ok(disk_id)
    }

    pub(crate) fn verify(
        &self,
        device: &File,
        size: u64,
        disk_id: u32,
        full: bool,
    ) -> io::Result<CardFingerprint> {
        let mut expected = self.mbr;
        expected[DISK_ID].copy_from_slice(&disk_id.to_le_bytes());
        let mut actual = [0; 512];
        device.read_exact_at(&mut actual, 0)?;
        if actual != expected {
            return Err(crate::invalid(
                "card MBR or recorded disk identifier differs",
            ));
        }
        let fingerprint = CardFingerprint::read(&mut &*device, size, 512)?;
        check_labels(&fingerprint)?;
        if fingerprint.parts != self.fingerprint.parts {
            return Err(crate::invalid(
                "card partition identities differ from the supplied image",
            ));
        }
        check_volumes(device, &self.parts)?;
        if read_generation(device, &self.parts[0])? != self.generation {
            return Err(crate::invalid(
                "card boot generation differs from the supplied image",
            ));
        }
        if full && !copy_matches(self.lock.file(), device, self.end())? {
            return Err(crate::invalid(
                "card contents differ from the supplied image",
            ));
        }
        for (part, tool) in
            self.parts
                .iter()
                .zip([Some("fsck.vfat"), Some("e2fsck"), None, Some("e2fsck")])
        {
            if let Some(tool) = tool {
                check_partition(device, part, tool)?;
            }
        }
        Ok(fingerprint)
    }
}

fn copy_matches(source: &File, device: &File, end: u64) -> io::Result<bool> {
    if device.metadata()?.is_file() {
        return crate::sparse::ranges_equal(source, device, 512, end - 512);
    }
    // A block device can report length zero through fstat and need not support
    // SEEK_HOLE. Read and compare every byte through its open descriptor.
    let mut a = vec![0; CHUNK];
    let mut b = vec![0; CHUNK];
    let mut offset = 512;
    while offset < end {
        let len = chunk_size(end - offset);
        source.read_exact_at(&mut a[..len], offset)?;
        device.read_exact_at(&mut b[..len], offset)?;
        if a[..len] != b[..len] {
            return Ok(false);
        }
        offset += len as u64;
    }
    Ok(true)
}

fn check_labels(fingerprint: &CardFingerprint) -> io::Result<()> {
    use FsFingerprint::{Ext4, Fat, Swap};
    let expected = ["HATOS-BOOT", "hatos-root", "hatos-swap", "hatos-data"];
    if fingerprint.parts.len() != expected.len() {
        return Err(crate::invalid("expected four HATOS partitions"));
    }
    for (part, wanted) in fingerprint.parts.iter().zip(expected) {
        let ((Some(Fat { label, .. }), 1)
        | (Some(Ext4 { label, .. }), 2 | 4)
        | (Some(Swap { label, .. }), 3)) = (&part.filesystem, part.index)
        else {
            return Err(crate::invalid(format!(
                "unexpected filesystem on partition {}",
                part.index
            )));
        };
        if label != wanted {
            return Err(crate::invalid(format!(
                "partition {} label {label:?}, expected {wanted:?}",
                part.index
            )));
        }
    }
    Ok(())
}

fn check_volumes(file: &File, parts: &[Partition; 4]) -> io::Result<()> {
    for (index, wanted) in [(1, "hatos-root"), (3, "hatos-data")] {
        let data = probe_data(file, &parts[index])
            .map_err(|error| crate::invalid(format!("partition {}: {error}", index + 1)))?;
        if data.state != VolumeState::Clean {
            return Err(crate::invalid(format!(
                "partition {} is {:?}; check the image before flashing",
                index + 1,
                data.state
            )));
        }
        if index == 3 {
            check_data_identity(&data, &parts[index]).map_err(io::Error::other)?;
        } else if data.label != wanted
            || data.blocks.saturating_mul(u64::from(data.block_size)) > parts[index].len()
        {
            return Err(crate::invalid("invalid root partition label or geometry"));
        }
    }
    let mut page = [0; 4096];
    file.read_exact_at(&mut page, parts[2].offset())?;
    let swap = hatos_fsprobe::SwapHeader::parse(&page).map_err(io::Error::other)?;
    if swap.length_bytes() != parts[2].len() {
        return Err(crate::invalid(
            "swap header length differs from the partition",
        ));
    }
    Ok(())
}

fn write_ranges(
    source: &File,
    destination: &File,
    end: u64,
    mut extents: Vec<(u64, u64)>,
    loop_fixture: bool,
    progress: &mut dyn Write,
) -> io::Result<()> {
    let mut data = vec![0; CHUNK];
    let zero = vec![0; CHUNK];
    let mut offset = 512;
    let mut next_percent = 5;
    extents.push((end, end));
    for (start, stop) in extents {
        while offset < stop || offset < start {
            let writing_data = offset >= start;
            let limit = if writing_data { stop } else { start };
            let len = chunk_size(limit - offset);
            if writing_data {
                source.read_exact_at(&mut data[..len], offset)?;
                destination.write_all_at(&data[..len], offset)?;
            } else {
                card_sys::zero_range(destination, offset, len as u64, &zero[..len], loop_fixture)?;
            }
            offset += len as u64;
            while next_percent <= (100 * offset / end) {
                writeln!(progress, "Flashing SD card: {next_percent}%")?;
                next_percent += 5;
            }
        }
    }
    Ok(())
}

fn chunk_size(remaining: u64) -> usize {
    usize::try_from(remaining).unwrap_or(CHUNK).min(CHUNK)
}

fn check_partition(file: &File, part: &Partition, tool: &str) -> io::Result<()> {
    let copy = tempfile::NamedTempFile::new()?;
    copy.as_file().set_len(part.len())?;
    if file.metadata()?.is_file() {
        crate::sparse::copy_range(
            file,
            part.offset(),
            copy.as_file(),
            0,
            part.len(),
            crate::sparse::ZeroMode::Skip,
        )?;
    } else {
        copy_block_partition(file, part, copy.as_file())?;
    }
    run_checker(tool, part, copy.path())
}

fn copy_block_partition(file: &File, part: &Partition, copy: &File) -> io::Result<()> {
    const BLOCK: usize = crate::sparse::BLOCK;
    static ZERO_BLOCK: [u8; BLOCK] = [0; BLOCK];
    let mut data = vec![0; CHUNK];
    let mut offset = 0;
    while offset < part.len() {
        let len = chunk_size(part.len() - offset);
        file.read_exact_at(&mut data[..len], part.offset() + offset)?;
        for (index, block) in data[..len].chunks(BLOCK).enumerate() {
            if block != &ZERO_BLOCK[..block.len()] {
                copy.write_all_at(block, offset + (index * BLOCK) as u64)?;
            }
        }
        offset += len as u64;
    }
    Ok(())
}

fn run_checker(tool: &str, part: &Partition, path: &Path) -> io::Result<()> {
    let flag = if tool == "e2fsck" { "-fn" } else { "-n" };
    let output = Command::new(tool)
        .arg(flag)
        .arg(path)
        .output()
        .map_err(|error| io::Error::other(format!("run {tool}: {error}")))?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{tool} {flag} failed at partition offset {}: {}{}",
            part.offset(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_a_pi_image_and_verifies_a_bounded_readback() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("fixture.img");
        let list = dir.path().join("root.list");
        let layout = dir.path().join("data-layout");
        std::fs::write(&list, "dir /etc 755 0 0\n").unwrap();
        std::fs::write(&layout, "version 1\n").unwrap();
        let mut args = crate::install::BuildArgs::new(image.clone(), list, layout);
        for (file, data) in [
            ("generation", "test-card\n"),
            ("config.txt", "firmware fixture"),
            (
                "cmdline.txt",
                "hatos.root=LABEL=hatos-root hatos.generation=test-card\n",
            ),
            ("bootcode.bin", "firmware fixture"),
            ("start.elf", "firmware fixture"),
            ("fixup.dat", "firmware fixture"),
            ("bcm2710-rpi-3-b.dtb", "firmware fixture"),
            ("overlays/disable-bt.dtbo", "firmware fixture"),
            ("kernel8.img", "firmware fixture"),
        ] {
            let path = dir.path().join(file.replace('/', "_"));
            std::fs::write(&path, data).unwrap();
            args.boot_files.push((file.into(), path));
        }
        crate::install::run_build(
            &args,
            &mbr::layout(IMAGE_BYTES).unwrap(),
            IMAGE_BYTES,
            crate::ext4::JOURNAL_MIB,
            &mut |_| {},
        )
        .unwrap();
        let source = CardImage::open(&image).unwrap();
        let target = tempfile::tempfile().unwrap();
        target.set_len(IMAGE_BYTES).unwrap();
        crate::sparse::copy_range(
            source.lock.file(),
            0,
            &target,
            0,
            source.end(),
            crate::sparse::ZeroMode::Skip,
        )
        .unwrap();
        let id = 0x7654_3210_u32;
        target
            .write_all_at(&id.to_le_bytes(), DISK_ID.start as u64)
            .unwrap();
        let fingerprint = source.verify(&target, IMAGE_BYTES, id, false).unwrap();
        assert_eq!(fingerprint.disk_id, Some(id));
        assert!(source.verify(&target, IMAGE_BYTES, id + 1, true).is_err());
        target.write_all_at(&[255], 4096).unwrap();
        let mismatch = source.verify(&target, IMAGE_BYTES, id, true).unwrap_err();
        assert!(mismatch.to_string().contains("card contents differ"));
    }

    #[test]
    fn block_partition_readback_copies_data_and_preserves_zero_ranges() {
        let device = tempfile::tempfile().unwrap();
        let copy = tempfile::tempfile().unwrap();
        let part = Partition {
            start_lba: 1,
            sectors: 257,
            kind: mbr::PartKind::Linux,
        };
        device.set_len(part.end() + 512).unwrap();
        copy.set_len(part.len()).unwrap();
        device.write_all_at(b"outside", part.end()).unwrap();
        device.write_all_at(b"inside", part.end() - 6).unwrap();

        copy_block_partition(&device, &part, &copy).unwrap();
        let mut bytes = Vec::new();
        (&copy).read_to_end(&mut bytes).unwrap();
        let (zeros, tail) = bytes.split_last_chunk::<6>().unwrap();
        assert_eq!(tail, b"inside");
        assert!(zeros.iter().all(|&byte| byte == 0));
        assert_eq!(bytes.len() as u64, part.len());
    }

    #[test]
    fn writes_data_and_zeroes_holes_but_leaves_the_tail() {
        let source = tempfile::tempfile().unwrap();
        let destination = tempfile::tempfile().unwrap();
        source.set_len(2048).unwrap();
        source.write_all_at(&[42; 512], 1024).unwrap();
        destination.write_all_at(&[255; 2560], 0).unwrap();
        write_ranges(
            &source,
            &destination,
            2048,
            vec![(1024, 1536)],
            false,
            &mut Vec::new(),
        )
        .unwrap();
        let mut result = [0; 2560];
        destination.read_exact_at(&mut result, 0).unwrap();
        assert_eq!(&result[..512], &[255; 512]);
        assert_eq!(&result[512..1024], &[0; 512]);
        assert_eq!(&result[1024..1536], &[42; 512]);
        assert_eq!(&result[1536..2048], &[0; 512]);
        assert_eq!(&result[2048..], &[255; 512]);
    }
}
