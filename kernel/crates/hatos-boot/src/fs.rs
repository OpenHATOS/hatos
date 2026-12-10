//! MBR partition inspection and ext4/FAT32 file loading over [`BlockDevice`].
//!
//! Reuses `kernel-core`'s `no_std` MBR, FAT32, and ext4 implementations so
//! `hatos-boot` can implement `mmc part`, `ext4load`, and `fatload` with zero C code.

extern crate alloc;

use alloc::vec::Vec;
use kernel_core::{
    abi::file_mode,
    block::{BlockDevice, MbrPartition, PartitionDevice, SECTOR_SIZE, read_mbr_partitions},
    ext4::{ErrorPolicy, Ext4Fs, MountOptions, ROOT_INO},
    fat32::Fat32Fs,
};

use crate::{
    cmd::parse_hex_or_dec,
    mem::{BOOTLOADER_RESERVED_END, BOOTLOADER_RESERVED_START, RAM_END},
};

/// Parsed `<dev>:<part>` device/partition specifier (for example `0:2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DevPart {
    /// 0-based MMC device number (`0` on Raspberry Pi 3 B).
    pub dev: u8,
    /// 1-based primary or logical MBR partition number.
    pub part: u8,
}

/// Validated `ext4load` / `fatload` command request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadRequest<'a> {
    /// Target MMC device and partition.
    pub dev_part: DevPart,
    /// Physical RAM address to load file bytes into.
    pub addr: u64,
    /// Path inside the filesystem (leading `/` optional).
    pub path: &'a str,
}

/// Errors returned by storage and filesystem operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsError {
    /// Invalid CLI arguments or unsupported interface (only `mmc` is supported).
    InvalidUsage,
    /// Requested partition number is not present in the MBR.
    PartitionNotFound,
    /// Load address falls outside usable RAM or overlaps `hatos-boot`.
    AddressOutOfBounds,
    /// Block device I/O error.
    Io(i64),
    /// Filesystem mount or metadata error.
    MountFailed,
    /// Requested path was not found or is not a regular file.
    NotFound,
    /// File is larger than the available destination buffer.
    FileTooLarge,
}

/// Thin `&mut D` adapter so `PartitionDevice`, `Ext4`, and `Fat32Fs` can borrow a block device.
pub struct BorrowedBlock<'a, D: BlockDevice>(pub &'a mut D);

impl<D: BlockDevice> BlockDevice for BorrowedBlock<'_, D> {
    fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        self.0.read_sector(lba, buf)
    }

    fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        self.0.write_sector(lba, buf)
    }

    fn flush(&mut self) -> Result<(), i64> {
        self.0.flush()
    }

    fn read_only(&self) -> bool {
        self.0.read_only()
    }

    fn sector_count(&self) -> u64 {
        self.0.sector_count()
    }
}

/// Parse a U-Boot `<dev>:<part>` string (for example `"0:2"`).
///
/// # Errors
///
/// Returns [`FsError::InvalidUsage`] if malformed or out of range (`dev == 0`, `part != 0`).
pub fn parse_dev_part(spec: &str) -> Result<DevPart, FsError> {
    let (dev_s, part_s) = spec.split_once(':').ok_or(FsError::InvalidUsage)?;
    let dev = dev_s.parse::<u8>().map_err(|_| FsError::InvalidUsage)?;
    let part = part_s.parse::<u8>().map_err(|_| FsError::InvalidUsage)?;
    if dev != 0 || part == 0 {
        return Err(FsError::InvalidUsage);
    }
    Ok(DevPart { dev, part })
}

/// Parse and validate `<iface> <dev:part> <addr> <path>` for `ext4load` / `fatload`.
///
/// # Errors
///
/// Returns [`FsError::InvalidUsage`] or [`FsError::AddressOutOfBounds`].
pub fn parse_load_args<'a>(args: &[&'a str]) -> Result<LoadRequest<'a>, FsError> {
    if args.len() != 4 || args[0] != "mmc" {
        return Err(FsError::InvalidUsage);
    }
    let dev_part = parse_dev_part(args[1])?;
    let addr = parse_hex_or_dec(args[2]).ok_or(FsError::InvalidUsage)?;
    if !is_valid_load_range(addr, 1) {
        return Err(FsError::AddressOutOfBounds);
    }
    let path = args[3];
    if path.is_empty() {
        return Err(FsError::InvalidUsage);
    }
    Ok(LoadRequest {
        dev_part,
        addr,
        path,
    })
}

/// Read the validated primary and logical MBR partitions.
///
/// # Errors
///
/// Returns [`FsError::Io`] if the partition table cannot be read or is inconsistent.
pub fn list_partitions<D: BlockDevice>(dev: &mut D) -> Result<Vec<MbrPartition>, FsError> {
    read_mbr_partitions(dev).map_err(FsError::Io)
}

/// Open primary or logical MBR partition `part_num` as a bounded [`PartitionDevice`].
///
/// # Errors
///
/// Returns [`FsError::Io`] or [`FsError::PartitionNotFound`].
pub fn open_partition<D: BlockDevice>(
    dev: &mut D,
    part_num: u8,
) -> Result<PartitionDevice<BorrowedBlock<'_, D>>, FsError> {
    let parts = list_partitions(dev)?;
    let part = parts
        .into_iter()
        .find(|p| p.index == part_num)
        .ok_or(FsError::PartitionNotFound)?;
    PartitionDevice::new(BorrowedBlock(dev), part.start_lba, part.sector_count).map_err(FsError::Io)
}

/// Load a regular file from an ext4 partition into `dst`, returning bytes read.
///
/// # Errors
///
/// Returns [`FsError`] if the partition cannot be mounted, path is missing, or file exceeds `dst`.
pub fn read_ext4_file<D: BlockDevice>(
    dev: &mut D,
    part_num: u8,
    path: &str,
    dst: &mut [u8],
) -> Result<usize, FsError> {
    let part = open_partition(dev, part_num)?;
    let opts = MountOptions {
        read_only: true,
        no_recovery: true,
        errors: ErrorPolicy::Continue,
        commit_seconds: 5,
    };
    let mut fs = Ext4Fs::mount(part, opts).map_err(|_| FsError::MountFailed)?;

    let mut ino = ROOT_INO;
    let mut walked = false;
    for comp in path.split('/').filter(|s| !s.is_empty()) {
        ino = fs.lookup(ino, comp).map_err(|_| FsError::NotFound)?;
        walked = true;
    }
    if !walked {
        return Err(FsError::NotFound);
    }

    let st = fs.stat(ino, 0).map_err(|_| FsError::NotFound)?;
    if (st.st_mode & file_mode::S_IFMT) != file_mode::S_IFREG {
        return Err(FsError::NotFound);
    }
    let size = usize::try_from(st.st_size).map_err(|_| FsError::FileTooLarge)?;
    if size > dst.len() {
        return Err(FsError::FileTooLarge);
    }

    let mut done = 0;
    while done < size {
        let n = fs
            .read(ino, done as u64, &mut dst[done..size])
            .map_err(|_| FsError::Io(-5))?;
        if n == 0 {
            break;
        }
        done += n;
    }
    Ok(done)
}

/// Load a regular file from a FAT32 partition into `dst`, returning bytes read.
///
/// # Errors
///
/// Returns [`FsError`] if the partition cannot be mounted, path is missing, or file exceeds `dst`.
pub fn read_fat_file<D: BlockDevice>(
    dev: &mut D,
    part_num: u8,
    path: &str,
    dst: &mut [u8],
) -> Result<usize, FsError> {
    let part = open_partition(dev, part_num)?;
    let mut fs = Fat32Fs::mount(part).map_err(|_| FsError::MountFailed)?;
    let rel = path.trim_start_matches('/');
    if rel.is_empty() {
        return Err(FsError::NotFound);
    }

    let st = fs.stat(rel).map_err(|_| FsError::NotFound)?;
    if (st.st_mode & file_mode::S_IFMT) != file_mode::S_IFREG {
        return Err(FsError::NotFound);
    }
    let size = usize::try_from(st.st_size).map_err(|_| FsError::FileTooLarge)?;
    if size > dst.len() {
        return Err(FsError::FileTooLarge);
    }

    let mut done = 0;
    while done < size {
        let n = fs
            .read_file(rel, done, &mut dst[done..size])
            .map_err(FsError::Io)?;
        if n == 0 {
            break;
        }
        done += n;
    }
    Ok(done)
}

/// Check that a load destination `[addr, addr + len)` is within usable RAM and does
/// not overlap `hatos-boot`'s relocated image.
#[must_use]
pub const fn is_valid_load_range(addr: u64, len: u64) -> bool {
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    if end > RAM_END {
        return false;
    }
    !(addr < BOOTLOADER_RESERVED_END && end > BOOTLOADER_RESERVED_START)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dev_part_and_load_args() {
        assert_eq!(parse_dev_part("0:2"), Ok(DevPart { dev: 0, part: 2 }));
        assert_eq!(parse_dev_part("0:1"), Ok(DevPart { dev: 0, part: 1 }));
        assert_eq!(parse_dev_part("1:1"), Err(FsError::InvalidUsage));
        assert_eq!(parse_dev_part("0:5"), Ok(DevPart { dev: 0, part: 5 }));
        assert_eq!(parse_dev_part("0:0"), Err(FsError::InvalidUsage));
        assert_eq!(parse_dev_part("0"), Err(FsError::InvalidUsage));

        let req = parse_load_args(&["mmc", "0:2", "0x00080000", "/boot/Image"]).expect("valid");
        assert_eq!(
            req,
            LoadRequest {
                dev_part: DevPart { dev: 0, part: 2 },
                addr: 0x0008_0000,
                path: "/boot/Image",
            }
        );

        // Reject loading directly on top of hatos-boot at 0x0400_0000.
        assert_eq!(
            parse_load_args(&["mmc", "0:2", "0x04000000", "/boot/Image"]),
            Err(FsError::AddressOutOfBounds)
        );
        // Reject unsupported interface.
        assert_eq!(
            parse_load_args(&["usb", "0:1", "0x00080000", "/boot/Image"]),
            Err(FsError::InvalidUsage)
        );
    }

    #[test]
    fn validates_load_ranges_against_ram_and_bootloader() {
        assert!(is_valid_load_range(0x0008_0000, 0x0200_0000));
        assert!(!is_valid_load_range(0x0008_0000, 0x0400_0000)); // collides with 0x0400_0000
        assert!(!is_valid_load_range(0x3c00_0000, 16));
    }

    struct VecDisk(Vec<u8>);

    impl BlockDevice for VecDisk {
        fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
            let off = (lba as usize) * SECTOR_SIZE;
            if off + SECTOR_SIZE > self.0.len() {
                return Err(-5);
            }
            buf.copy_from_slice(&self.0[off..off + SECTOR_SIZE]);
            Ok(())
        }
        fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
            let off = (lba as usize) * SECTOR_SIZE;
            if off + SECTOR_SIZE > self.0.len() {
                return Err(-5);
            }
            self.0[off..off + SECTOR_SIZE].copy_from_slice(buf);
            Ok(())
        }
        fn sector_count(&self) -> u64 {
            (self.0.len() / SECTOR_SIZE) as u64
        }
    }

    #[test]
    fn loads_files_from_real_mbr_fat32_and_ext4_partitions() {
        use std::process::Command;

        let tmp = std::env::temp_dir().join(format!("hatos-boot-fs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let root_dir = tmp.join("ext4-root");
        std::fs::create_dir_all(root_dir.join("boot")).expect("create root dir");
        std::fs::write(root_dir.join("boot/Image"), b"HATOS-EXT4-KERNEL-PAYLOAD")
            .expect("write payload");

        let p2_path = tmp.join("p2.ext4");
        let ext4_status = Command::new("mke2fs")
            .args([
                "-q",
                "-t",
                "ext4",
                "-b",
                "4096",
                "-I",
                "256",
                "-O",
                "none,has_journal,ext_attr,filetype,extent,flex_bg,sparse_super,large_file,huge_file,dir_nlink,extra_isize,metadata_csum",
                "-J",
                "size=4",
                "-d",
            ])
            .arg(&root_dir)
            .arg(&p2_path)
            .arg("16M")
            .status()
            .expect("run mke2fs");
        assert!(ext4_status.success(), "mke2fs failed");

        let p1_path = tmp.join("p1.vfat");
        let p1_file = std::fs::File::create(&p1_path).expect("create p1");
        p1_file.set_len(34 * 1024 * 1024).expect("size p1");
        drop(p1_file);
        let fat_status = Command::new("mkfs.vfat")
            .args(["-F", "32"])
            .arg(&p1_path)
            .status()
            .expect("run mkfs.vfat");
        assert!(fat_status.success(), "mkfs.vfat failed");

        let p1_bytes = std::fs::read(&p1_path).expect("read p1");
        let p2_bytes = std::fs::read(&p2_path).expect("read p2");
        let _ = std::fs::remove_dir_all(&tmp);

        let p1_start: u32 = 2048;
        let p1_sectors = u32::try_from(p1_bytes.len() / SECTOR_SIZE).expect("p1 sectors");
        let p2_start = p1_start + p1_sectors;
        let p2_sectors = u32::try_from(p2_bytes.len() / SECTOR_SIZE).expect("p2 sectors");
        let total_bytes = ((p2_start + p2_sectors) as usize) * SECTOR_SIZE;

        let mut disk_bytes = vec![0u8; total_bytes];
        // Write MBR partition entries for p1 (0x0c FAT32) and p2 (0x83 ext4).
        let write_part = |mbr: &mut [u8], idx: usize, ptype: u8, start: u32, count: u32| {
            let base = 446 + idx * 16;
            mbr[base + 4] = ptype;
            mbr[base + 8..base + 12].copy_from_slice(&start.to_le_bytes());
            mbr[base + 12..base + 16].copy_from_slice(&count.to_le_bytes());
        };
        write_part(&mut disk_bytes, 0, 0x0c, p1_start, p1_sectors);
        write_part(&mut disk_bytes, 1, 0x83, p2_start, p2_sectors);
        disk_bytes[510] = 0x55;
        disk_bytes[511] = 0xaa;

        let p1_off = (p1_start as usize) * SECTOR_SIZE;
        let p2_off = (p2_start as usize) * SECTOR_SIZE;
        disk_bytes[p1_off..p1_off + p1_bytes.len()].copy_from_slice(&p1_bytes);
        disk_bytes[p2_off..p2_off + p2_bytes.len()].copy_from_slice(&p2_bytes);

        let mut disk = VecDisk(disk_bytes);

        // Seed a file inside FAT32 p1 via Fat32Fs.
        {
            let part1 = open_partition(&mut disk, 1).expect("open p1");
            let mut fat = Fat32Fs::mount(part1).expect("mount fat32");
            fat.create_file("cmdline.txt", true)
                .expect("create cmdline");
            fat.write_file("cmdline.txt", 0, b"hatos.root=LABEL=hatos-root-a\n")
                .expect("write cmdline");
        }

        let parts = list_partitions(&mut disk).expect("list mbr");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].part_type, 0x0c);
        assert_eq!(parts[1].part_type, 0x83);

        let mut buf = [0u8; 128];
        let fat_n = read_fat_file(&mut disk, 1, "/cmdline.txt", &mut buf).expect("fatload");
        assert_eq!(&buf[..fat_n], b"hatos.root=LABEL=hatos-root-a\n");

        let ext4_n = read_ext4_file(&mut disk, 2, "/boot/Image", &mut buf).expect("ext4load");
        assert_eq!(&buf[..ext4_n], b"HATOS-EXT4-KERNEL-PAYLOAD");

        assert_eq!(
            read_ext4_file(&mut disk, 2, "/boot/missing", &mut buf),
            Err(FsError::NotFound)
        );
    }
}
