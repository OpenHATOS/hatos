//! Prepare and verify the bytes written to a physical HATOS card.

use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::FileExt,
    path::Path,
    process::Command,
};

use crate::{
    boot_env,
    card_fingerprint::{CardFingerprint, FsFingerprint},
    card_sys,
    fat::{check_firmware_role, read_fat_file},
    lock::{ImageLock, lock_image},
    mbr::{self, IMAGE_BYTES, LayoutKind, PartKind, Partition},
    probe::{VolumeState, check_data_identity, probe_data, read_generation},
    sparse::data_extents,
};

const CHUNK: usize = 4 * 1024 * 1024;
const DISK_ID: std::ops::Range<usize> = 0x1b8..0x1bc;

/// A locked, verified source image and its physical copy boundary.
pub(crate) struct CardImage {
    lock: ImageLock,
    mbr: [u8; 512],
    parts: Vec<(usize, Partition)>,
    pub(crate) kind: LayoutKind,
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
        let (kind, parts) = mbr::detect_layout(&mbr, IMAGE_BYTES).ok_or_else(|| {
            crate::invalid("source image's partition table differs from the HATOS layouts")
        })?;

        let volumes: Vec<_> = if kind == LayoutKind::Ab2 {
            let logical = mbr::read_ab2_volumes(&mut &*file, &parts)?;
            (1..=3)
                .zip(parts[..3].iter().copied())
                .chain((5..=7).zip(logical))
                .collect()
        } else {
            (1..=4).zip(parts).collect()
        };
        let boot = &volumes[0].1;
        let generation = read_generation(file, boot)?;
        match kind {
            LayoutKind::Single => {
                let kernel8 = read_boot(file, boot, "kernel8.img")?;
                check_boot_assets(file, boot)?;
                check_single_cmdline(
                    &read_boot(file, boot, "cmdline.txt")?,
                    &kernel8,
                    &generation,
                )?;
            }
            LayoutKind::Ab1 => {
                check_boot_assets(file, boot)?;
                check_selector(file, boot)?;
                boot_env::check_usable(file)
                    .map_err(|error| crate::invalid(format!("source image: {error}")))?;
            }
            LayoutKind::Ab2 => {
                for ((number, bank), marker) in volumes[..3].iter().zip(["bootstrap", "a", "b"]) {
                    check_boot_assets(file, bank)?;
                    check_selector(file, bank)?;
                    check_firmware_role(file, bank.offset(), bank.len(), marker)
                        .map_err(|error| crate::invalid(format!("p{number}: {error}")))?;
                }
                check_ab2_env(file)?;
            }
        }
        let fingerprint = CardFingerprint::read(&mut file.try_clone()?, IMAGE_BYTES, 512)?;
        check_labels(&fingerprint, kind)?;
        check_volumes(file, &volumes, kind)?;
        Ok(Self {
            lock,
            mbr,
            parts: volumes,
            kind,
            generation,
            fingerprint,
        })
    }

    pub(crate) fn end(&self) -> u64 {
        self.parts.last().map_or(0, |(_, part)| part.end())
    }

    pub(crate) fn check_tools() -> io::Result<()> {
        for tool in ["fsck.vfat", "e2fsck"] {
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
        check_labels(&fingerprint, self.kind)?;
        if fingerprint.parts != self.fingerprint.parts {
            return Err(crate::invalid(
                "card partition identities differ from the supplied image",
            ));
        }
        check_volumes(device, &self.parts, self.kind)?;
        if self.kind == LayoutKind::Ab1 {
            // The guest changes the environment on every update, so only a
            // usable pair is required here; `--full` compares the exact bytes.
            boot_env::check_usable(device)
                .map_err(|error| crate::invalid(format!("card: {error}")))?;
        }
        if self.kind == LayoutKind::Ab2 {
            check_ab2_env(device)?;
        }
        if read_generation(device, &self.parts[0].1)? != self.generation {
            return Err(crate::invalid(
                "card boot generation differs from the supplied image",
            ));
        }
        if full && !copy_matches(self.lock.file(), device, self.end())? {
            return Err(crate::invalid(
                "card contents differ from the supplied image",
            ));
        }
        for (_, part) in &self.parts {
            let tool = match part.kind {
                PartKind::Fat32Lba => "fsck.vfat",
                PartKind::Linux => "e2fsck",
                PartKind::LinuxSwap | PartKind::ExtendedLba => continue,
            };
            check_partition(device, part, tool)?;
        }
        Ok(fingerprint)
    }
}

fn read_boot(file: &File, partition: &Partition, name: &str) -> io::Result<Vec<u8>> {
    read_fat_file(file, partition.offset(), partition.len(), name)
        .and_then(|bytes| {
            if bytes.is_empty() {
                Err(crate::invalid("empty boot file"))
            } else {
                Ok(bytes)
            }
        })
        .map_err(|error| {
            crate::invalid(format!(
                "source boot file {name}: {error}; run just sd-image-pi"
            ))
        })
}

fn check_boot_assets(file: &File, boot: &Partition) -> io::Result<()> {
    for name in [
        "bootcode.bin",
        "start.elf",
        "fixup.dat",
        "bcm2710-rpi-3-b.dtb",
        "overlays/disable-bt.dtbo",
        "config.txt",
    ] {
        read_boot(file, boot, name)?;
    }
    Ok(())
}

fn check_selector(file: &File, boot: &Partition) -> io::Result<()> {
    let kernel8 = read_boot(file, boot, "kernel8.img")?;
    if kernel8.windows(10).any(|bytes| bytes == b"hatos-boot") {
        Ok(())
    } else {
        Err(crate::invalid(
            "the A/B image's kernel8.img is not hatos-boot; run just sd-image-pi",
        ))
    }
}

fn check_ab2_env(file: &File) -> io::Result<()> {
    boot_env::check_usable(file)?;
    if boot_env::read_selected(file)?.is_some_and(|copy| copy.get("hatos_layout") == Some("ab2")) {
        Ok(())
    } else {
        Err(crate::invalid(
            "ab2 boot environment lacks its layout marker",
        ))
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

/// The single layout's boot command line: the chainloader or the `hatos-root`
/// label, the matching generation, and no disposable QEMU flag.
fn check_single_cmdline(cmdline: &[u8], kernel8: &[u8], generation: &str) -> io::Result<()> {
    let chainloader = kernel8.windows(14).any(|bytes| bytes == b"HATOS-UARTBOOT");
    let cmdline = std::str::from_utf8(cmdline).map_err(io::Error::other)?;
    let tokens: Vec<_> = cmdline.split_whitespace().collect();
    let has_root = tokens.contains(&"hatos.root=LABEL=hatos-root");
    let has_any_root = tokens.iter().any(|token| token.starts_with("hatos.root="));
    if (!chainloader && !has_root)
        || (has_any_root
            && (!has_root || !tokens.contains(&format!("hatos.generation={generation}").as_str())))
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
    Ok(())
}

fn check_labels(fingerprint: &CardFingerprint, kind: LayoutKind) -> io::Result<()> {
    use FsFingerprint::{Ext4, Fat, Swap};
    let expected = kind.labels();
    if fingerprint.parts.len() != expected.len() {
        return Err(crate::invalid(format!(
            "expected {} HATOS volumes",
            expected.len()
        )));
    }
    for (part, &wanted) in fingerprint.parts.iter().zip(expected) {
        let index = part.index;
        let ((Some(Fat { label, .. }), LayoutKind::Ab2, 1..=3)
        | (Some(Fat { label, .. }), _, 1)
        | (Some(Ext4 { label, .. }), LayoutKind::Ab2, 5..=7)
        | (Some(Ext4 { label, .. }), LayoutKind::Ab1, 2..=4)
        | (Some(Ext4 { label, .. }), LayoutKind::Single, 2 | 4)
        | (Some(Swap { label, .. }), LayoutKind::Single, 3)) = (&part.filesystem, kind, index)
        else {
            return Err(crate::invalid(format!(
                "unexpected filesystem on partition {index}"
            )));
        };
        if label != wanted {
            return Err(crate::invalid(format!(
                "partition {index} label {label:?}, expected {wanted:?}"
            )));
        }
    }
    Ok(())
}

fn check_volumes(file: &File, parts: &[(usize, Partition)], kind: LayoutKind) -> io::Result<()> {
    let labels = kind.labels();
    for ((number, part), label) in parts.iter().zip(labels) {
        match part.kind {
            PartKind::Linux => {
                let data = probe_data(file, part)
                    .map_err(|error| crate::invalid(format!("partition {number}: {error}")))?;
                if data.state != VolumeState::Clean {
                    return Err(crate::invalid(format!(
                        "partition {number} is {:?}; check the image before flashing",
                        data.state
                    )));
                }
                if *label == "hatos-data" {
                    check_data_identity(&data, part).map_err(io::Error::other)?;
                } else if data.label != *label
                    || data.blocks.saturating_mul(u64::from(data.block_size)) > part.len()
                {
                    return Err(crate::invalid("invalid root partition label or geometry"));
                }
            }
            PartKind::LinuxSwap => {
                let mut page = [0; 4096];
                file.read_exact_at(&mut page, part.offset())?;
                let swap = hatos_fsprobe::SwapHeader::parse(&page).map_err(io::Error::other)?;
                if swap.length_bytes() != part.len() {
                    return Err(crate::invalid(
                        "swap header length differs from the partition",
                    ));
                }
            }
            PartKind::Fat32Lba | PartKind::ExtendedLba => {}
        }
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

    /// Build a Pi image of `kind` under a temporary directory with fake firmware.
    fn build_fixture(
        dir: &tempfile::TempDir,
        kind: LayoutKind,
        kernel8: &[u8],
    ) -> std::path::PathBuf {
        let image = dir.path().join("fixture.img");
        let list = dir.path().join("root.list");
        let layout = dir.path().join("data-layout");
        std::fs::write(&list, "dir /etc 755 0 0\n").unwrap();
        std::fs::write(&layout, "version 1\ndir /var 755\ndir /var/lib 755\n").unwrap();
        let mut args = crate::install::BuildArgs::new(image.clone(), list, layout);
        let mut files = vec![
            ("generation", b"test-card\n".to_vec()),
            ("config.txt", b"firmware fixture".to_vec()),
            ("bootcode.bin", b"firmware fixture".to_vec()),
            ("start.elf", b"firmware fixture".to_vec()),
            ("fixup.dat", b"firmware fixture".to_vec()),
            ("bcm2710-rpi-3-b.dtb", b"firmware fixture".to_vec()),
            ("overlays/disable-bt.dtbo", b"firmware fixture".to_vec()),
            ("kernel8.img", kernel8.to_vec()),
        ];
        if kind == LayoutKind::Single {
            files.push((
                "cmdline.txt",
                b"hatos.root=LABEL=hatos-root hatos.generation=test-card\n".to_vec(),
            ));
        }
        for (file, data) in files {
            let path = dir.path().join(file.replace('/', "_"));
            std::fs::write(&path, data).unwrap();
            args.boot_files.push((file.into(), path));
        }
        if kind != LayoutKind::Single {
            let kernel = dir.path().join("slot-Image");
            std::fs::write(&kernel, b"slot kernel").unwrap();
            args.layout = kind;
            args.slot_kernel = Some(kernel);
        }
        crate::install::run_build(
            &args,
            &mbr::layout_of(kind, IMAGE_BYTES).unwrap(),
            IMAGE_BYTES,
            crate::ext4::JOURNAL_MIB,
            &mut |_| {},
        )
        .unwrap();
        image
    }

    fn copy_to_target(source: &CardImage) -> File {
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
        target
    }

    #[test]
    fn validates_a_pi_image_and_verifies_a_bounded_readback() {
        let dir = tempfile::tempdir().unwrap();
        let image = build_fixture(&dir, LayoutKind::Single, b"firmware fixture");
        let source = CardImage::open(&image).unwrap();
        assert_eq!(source.kind, LayoutKind::Single);
        let target = copy_to_target(&source);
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
    fn validates_an_ab1_image_and_verifies_a_bounded_readback() {
        let dir = tempfile::tempdir().unwrap();
        let image = build_fixture(&dir, LayoutKind::Ab1, b"hatos-boot fixture");
        let source = CardImage::open(&image).unwrap();
        assert_eq!(source.kind, LayoutKind::Ab1);
        assert_eq!(source.generation, "test-card");
        let target = copy_to_target(&source);
        let id = 0x1234_5678_u32;
        target
            .write_all_at(&id.to_le_bytes(), DISK_ID.start as u64)
            .unwrap();
        let fingerprint = source.verify(&target, IMAGE_BYTES, id, true).unwrap();
        assert_eq!(fingerprint.parts.len(), 4);

        // The guest may legitimately change one copy: not full, still fine.
        let mut vars = boot_env::initial_vars();
        vars[1].1 = "b".into();
        let newer = boot_env::encode(2, &vars).unwrap();
        target
            .write_all_at(&newer, boot_env::ENV_OFFSETS[1])
            .unwrap();
        source.verify(&target, IMAGE_BYTES, id, false).unwrap();
        let exact = source.verify(&target, IMAGE_BYTES, id, true).unwrap_err();
        assert!(
            exact.to_string().contains("card contents differ"),
            "{exact}"
        );

        // Both copies gone: the card cannot select a slot.
        for offset in boot_env::ENV_OFFSETS {
            target.write_all_at(&[0; 64], offset).unwrap();
        }
        let lost = source.verify(&target, IMAGE_BYTES, id, false).unwrap_err();
        assert!(lost.to_string().contains("environment"), "{lost}");
    }

    #[test]
    fn ab2_provisioning_verifies_all_volumes_and_detects_a_torn_extended_record() {
        let dir = tempfile::tempdir().unwrap();
        let image = build_fixture(&dir, LayoutKind::Ab2, b"hatos-boot fixture");
        let source = CardImage::open(&image).unwrap();
        assert_eq!(source.kind, LayoutKind::Ab2);
        let target = copy_to_target(&source);
        let id = 0xab02_3705_u32;
        target
            .write_all_at(&id.to_le_bytes(), DISK_ID.start as u64)
            .unwrap();
        let fingerprint = source.verify(&target, IMAGE_BYTES, id, true).unwrap();
        let indexes: Vec<_> = fingerprint.parts.iter().map(|part| part.index).collect();
        assert_eq!(indexes, [1, 2, 3, 5, 6, 7]);
        let extended = mbr::ab2_layout(IMAGE_BYTES).unwrap().primary[3];
        target
            .write_all_at(&[0, 0], extended.offset() + 510)
            .unwrap();
        let error = source.verify(&target, IMAGE_BYTES, id, false).unwrap_err();
        assert!(
            error.to_string().contains("extended partition record"),
            "{error}"
        );
    }

    #[test]
    fn an_ab1_image_without_hatos_boot_as_kernel8_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let image = build_fixture(&dir, LayoutKind::Ab1, b"some other kernel");
        let error = CardImage::open(&image).err().unwrap();
        assert!(error.to_string().contains("not hatos-boot"), "{error}");
    }

    #[test]
    fn a_card_laid_out_for_the_other_layout_is_refused() {
        let ab1 = tempfile::tempdir().unwrap();
        let single = tempfile::tempdir().unwrap();
        let ab1_image = build_fixture(&ab1, LayoutKind::Ab1, b"hatos-boot fixture");
        let single_image = build_fixture(&single, LayoutKind::Single, b"firmware fixture");
        let source = CardImage::open(&ab1_image).unwrap();
        let other = CardImage::open(&single_image).unwrap();
        let target = copy_to_target(&other);
        let error = source.verify(&target, IMAGE_BYTES, 0, false).unwrap_err();
        assert!(error.to_string().contains("MBR"), "{error}");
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
