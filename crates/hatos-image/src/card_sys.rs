//! Linux block-device inspection for guarded physical SD flashing.

use std::{
    collections::HashSet,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStringExt,
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

/// Kernel device number for a block device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeviceNumber(pub u32, pub u32);

impl std::fmt::Display for DeviceNumber {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(fmt, "{}:{}", self.0, self.1)
    }
}

/// Kernel media identity and geometry obtained from a single opened descriptor.
#[derive(Debug, PartialEq, Eq)]
pub struct BlockInfo {
    /// Device major and minor.
    pub device: DeviceNumber,
    /// Sequence number of this disk attachment.
    pub disk_sequence: u64,
    /// Device size in bytes.
    pub size_bytes: u64,
    /// Logical sector size in bytes.
    pub logical_block: u32,
}

/// The inspected whole disk and its direct partitions in sysfs.
#[derive(Debug, PartialEq, Eq)]
pub struct SysDisk {
    /// Whole-disk path resolved under sysfs.
    pub path: PathBuf,
    /// Attachment sequence currently associated with the device number.
    pub disk_sequence: u64,
    /// Whether the kernel marks this disk as removable.
    pub removable: bool,
    /// The transport reported by ancestor device subsystems, when supported.
    pub transport: Option<Transport>,
    /// Block device numbers of the current primary and logical partitions.
    pub partitions: Vec<(u32, DeviceNumber)>,
    /// Kernel consumers of the disk and its partitions.
    pub holders: Vec<PathBuf>,
}

/// Supported transports for a removable card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// USB card reader.
    Usb,
    /// MMC or SD controller.
    Mmc,
}

/// Validate a by-id path component without following it or opening a device.
///
/// # Errors
/// Only a single device name under `/dev/disk/by-id` is accepted.
pub fn by_id_name(path: &Path) -> io::Result<&str> {
    let name = path.strip_prefix("/dev/disk/by-id").ok();
    match name.and_then(|name| {
        let mut parts = name.components();
        match (parts.next(), parts.next()) {
            (Some(Component::Normal(base)), None) => base.to_str(),
            _ => None,
        }
    }) {
        Some(name) => Ok(name),
        _ => Err(crate::invalid(
            "expected a whole-disk path under /dev/disk/by-id",
        )),
    }
}

/// Get the device number to which a by-id symlink currently resolves.
///
/// # Errors
/// Returns an error when the path is invalid, is not a symlink, or does not
/// resolve to a block device.
pub fn linked_device(link: &Path) -> io::Result<DeviceNumber> {
    by_id_name(link)?;
    fs::read_link(link)?;
    device_number(&fs::metadata(link)?)
}

pub(crate) fn card_name(path: &Path, allow_loop: bool) -> io::Result<(&str, bool)> {
    if allow_loop
        && path.parent() == Some(Path::new("/dev"))
        && let Some(name) = path.file_name().and_then(|name| name.to_str())
        && name.strip_prefix("loop").is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        return Ok((name, true));
    }
    by_id_name(path).map(|name| (name, false))
}

pub(crate) fn path_device(path: &Path, loop_fixture: bool) -> io::Result<DeviceNumber> {
    if loop_fixture {
        return device_number(&fs::metadata(path)?);
    }
    linked_device(path)
}

pub(crate) fn check_loop_backing(path: &Path) -> io::Result<()> {
    let raw = fs::read(path.join("loop/backing_file"))?;
    let backing = raw.strip_suffix(b"\n").unwrap_or(&raw);
    let backing = fs::canonicalize(PathBuf::from(OsString::from_vec(backing.to_vec())))?;
    let fixtures = fs::canonicalize("build/fixtures")?;
    if !backing.starts_with(fixtures) || !backing.is_file() {
        return Err(crate::invalid(
            "loop backing file must be under build/fixtures",
        ));
    }
    Ok(())
}

fn device_number(metadata: &fs::Metadata) -> io::Result<DeviceNumber> {
    if !metadata.file_type().is_block_device() {
        return Err(crate::invalid("file is not a block device"));
    }
    let rdev = metadata.rdev();
    Ok(DeviceNumber(libc::major(rdev), libc::minor(rdev)))
}

/// Claim the block device exclusively for a flash or read-only recovery.
/// The caller must validate its device identity before writing through it.
///
/// # Errors
/// Returns the open error, including a busy block device.
pub fn open_exclusive(path: &Path, write: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(libc::O_EXCL | libc::O_CLOEXEC)
        .open(path)
}

/// Inspect the open block device, using the fd for every query.
///
/// # Errors
/// Returns an error for a non-block file or unavailable block information.
pub fn block_info(file: &File) -> io::Result<BlockInfo> {
    let device = device_number(&file.metadata()?)?;
    // From the Linux UAPI header linux/fs.h.
    let disk_sequence = ioctl_read(file, libc::_IOR::<u64>(0x12, 128))?;
    let size_bytes = ioctl_read(file, libc::_IOR::<libc::size_t>(0x12, 114))?;
    let logical_block: libc::c_int = ioctl_read(file, libc::BLKSSZGET)?;
    let logical_block =
        u32::try_from(logical_block).map_err(|_| crate::invalid("invalid logical block size"))?;
    Ok(BlockInfo {
        device,
        disk_sequence,
        size_bytes,
        logical_block,
    })
}

#[expect(
    unsafe_code,
    reason = "read fixed-width Linux block-device ioctl results"
)]
fn ioctl_read<T: Default>(file: &File, command: libc::Ioctl) -> io::Result<T> {
    let mut value = T::default();
    // SAFETY: The callers select a Linux block ioctl and the exact output type
    // for that ioctl. The descriptor and stack output both live through the call.
    let result = unsafe { libc::ioctl(file.as_raw_fd(), command, &raw mut value) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}

/// Inspect the live sysfs entry for a whole device number.
///
/// # Errors
/// Returns an error for a partition or when a sysfs record cannot be read.
pub fn sys_disk(device: DeviceNumber) -> io::Result<SysDisk> {
    let path = fs::canonicalize(Path::new("/sys/dev/block").join(device.to_string()))?;
    let fields = fs::read_to_string(path.join("uevent"))?;
    if !fields.lines().any(|line| line == "DEVTYPE=disk") {
        return Err(crate::invalid("by-id path resolves to a partition"));
    }
    let disk_sequence = sys_number(&path.join("diskseq"))?;
    let removable: u8 = sys_number(&path.join("removable"))?;
    if removable > 1 {
        return Err(crate::invalid("invalid sysfs removable flag"));
    }
    let mut holders = sys_holders(&path)?;
    let mut partitions = Vec::new();
    for child in path.read_dir()? {
        let child = child?.path();
        let index = match sys_number(&child.join("partition")) {
            Ok(index) => index,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        let device = parse_dev(fs::read_to_string(child.join("dev"))?.trim())?;
        holders.extend(sys_holders(&child)?);
        partitions.push((index, device));
    }
    partitions.sort_unstable_by_key(|(index, _)| *index);
    let transport = sys_transport(&path)?;
    Ok(SysDisk {
        path,
        disk_sequence,
        removable: removable == 1,
        transport,
        partitions,
        holders,
    })
}

pub(crate) fn device_description(disk: &SysDisk) -> io::Result<[Option<String>; 3]> {
    let read = |path: &Path| fs::read_to_string(path);
    Ok([
        description_attribute(&disk.path, "vendor", read)?,
        description_attribute(&disk.path, "model", read)?,
        description_attribute(&disk.path, "serial", read)?,
    ])
}

fn description_attribute(
    path: &Path,
    name: &str,
    read: impl Fn(&Path) -> io::Result<String>,
) -> io::Result<Option<String>> {
    for ancestor in path.ancestors() {
        for folder in [ancestor.join("device"), ancestor.to_path_buf()] {
            match read(&folder.join(name)) {
                Ok(value) => return Ok(Some(value.trim().to_owned())),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                // SCSI readers can expose a serial attribute without a serial value.
                Err(error) if name == "serial" && error.raw_os_error() == Some(libc::ENXIO) => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(None)
}

fn sys_holders(path: &Path) -> io::Result<Vec<PathBuf>> {
    path.join("holders")
        .read_dir()?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect()
}

fn sys_transport(path: &Path) -> io::Result<Option<Transport>> {
    for ancestor in path.ancestors() {
        let subsystem = match fs::read_link(ancestor.join("subsystem")) {
            Ok(subsystem) => subsystem,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        match subsystem.file_name().and_then(|name| name.to_str()) {
            Some("usb") => return Ok(Some(Transport::Usb)),
            Some("mmc" | "mmc_host") => return Ok(Some(Transport::Mmc)),
            _ => {}
        }
    }
    Ok(None)
}

fn sys_number<T: std::str::FromStr>(path: &Path) -> io::Result<T> {
    fs::read_to_string(path)?
        .trim()
        .parse()
        .map_err(|_| crate::invalid(format!("invalid number in {}", path.display())))
}

fn parse_dev(text: &str) -> io::Result<DeviceNumber> {
    let invalid = || crate::invalid(format!("invalid device number {text:?}"));
    let (major, minor) = text.split_once(':').ok_or_else(invalid)?;
    Ok(DeviceNumber(
        major.parse().map_err(|_| invalid())?,
        minor.parse().map_err(|_| invalid())?,
    ))
}

/// Device numbers and mountpoints in this process's Linux mount namespace.
///
/// # Errors
/// Returns an error when mountinfo is unavailable or malformed.
pub fn mounts() -> io::Result<Vec<(DeviceNumber, PathBuf)>> {
    parse_mounts(&fs::read("/proc/self/mountinfo")?)
}

fn parse_mounts(mountinfo: &[u8]) -> io::Result<Vec<(DeviceNumber, PathBuf)>> {
    mountinfo
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut fields = line.split(|b| *b == b' ').skip(2);
            let bad = || crate::invalid("invalid mountinfo line");
            let device = fields.next().ok_or_else(bad)?;
            let device = parse_dev(std::str::from_utf8(device).map_err(|_| bad())?)?;
            let mountpoint = unescape_proc_path(fields.nth(1).ok_or_else(bad)?)?;
            Ok((device, mountpoint))
        })
        .collect()
}

/// Device numbers of the current swap areas, including backing filesystems
/// of regular swap files.
///
/// # Errors
/// Returns an error when the swap list or any listed backing path cannot be read.
pub fn swaps() -> io::Result<Vec<DeviceNumber>> {
    let raw = fs::read("/proc/swaps")?;
    let mut lines = raw.split(|byte| *byte == b'\n');
    let header = lines.next().unwrap_or_default();
    if !header.starts_with(b"Filename") {
        return Err(crate::invalid("invalid /proc/swaps header"));
    }
    lines
        .filter(|line| !line.is_empty())
        .map(|line| {
            let path = line
                .split(u8::is_ascii_whitespace)
                .next()
                .filter(|word| !word.is_empty())
                .ok_or_else(|| crate::invalid("invalid /proc/swaps path"))?;
            let metadata = fs::metadata(unescape_proc_path(path)?)?;
            let raw = if metadata.file_type().is_block_device() {
                metadata.rdev()
            } else {
                metadata.dev()
            };
            Ok(DeviceNumber(libc::major(raw), libc::minor(raw)))
        })
        .collect()
}

/// Resolve the disks backing the main system mountpoints through sysfs
/// device-mapper, RAID and partition parents.
///
/// # Errors
/// Returns an error when a system mount's source cannot be resolved.
pub fn root_disks(mounts: &[(DeviceNumber, PathBuf)]) -> io::Result<HashSet<DeviceNumber>> {
    let mut visited = HashSet::new();
    let mut disks = HashSet::new();
    let mut found_root = false;
    for (device, point) in mounts {
        if matches!(point.to_str(), Some("/" | "/boot" | "/home" | "/var")) {
            found_root |= point == Path::new("/");
            backing_disks(*device, &mut visited, &mut disks)?;
        }
    }
    if !found_root || disks.is_empty() {
        return Err(crate::invalid(
            "cannot resolve the disks hosting the root filesystem",
        ));
    }
    Ok(disks)
}

fn backing_disks(
    device: DeviceNumber,
    visited: &mut HashSet<DeviceNumber>,
    disks: &mut HashSet<DeviceNumber>,
) -> io::Result<()> {
    if !visited.insert(device) {
        return Ok(());
    }
    let sys = fs::canonicalize(Path::new("/sys/dev/block").join(device.to_string()))?;
    let slave_dirs = match sys.join("slaves").read_dir() {
        Ok(children) => Some(children),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if let Some(children) = slave_dirs {
        let mut leaf = true;
        for slave in children {
            leaf = false;
            let number = fs::read_to_string(slave?.path().join("dev"))?;
            backing_disks(parse_dev(number.trim())?, visited, disks)?;
        }
        if !leaf {
            return Ok(());
        }
    }
    let event = fs::read_to_string(sys.join("uevent"))?;
    if event.lines().any(|line| line == "DEVTYPE=partition") {
        let parent = sys
            .parent()
            .ok_or_else(|| crate::invalid("partition has no parent in sysfs"))?;
        let number = fs::read_to_string(parent.join("dev"))?;
        backing_disks(parse_dev(number.trim())?, visited, disks)
    } else if event.lines().any(|line| line == "DEVTYPE=disk") {
        disks.insert(device);
        Ok(())
    } else {
        Err(crate::invalid(
            "unrecognized block type for system filesystem",
        ))
    }
}

fn unescape_proc_path(raw: &[u8]) -> io::Result<PathBuf> {
    let mut decoded = Vec::with_capacity(raw.len());
    let mut rest = raw;
    while let [byte, tail @ ..] = rest {
        rest = tail;
        if *byte != b'\\' {
            decoded.push(*byte);
            continue;
        }
        let Some(([a, b, c], tail)) = rest.split_first_chunk::<3>() else {
            return Err(crate::invalid("truncated path escape in /proc"));
        };
        let byte = match [a, b, c] {
            [b'0', b'4', b'0'] => b' ',
            [b'0', b'1', b'1'] => b'\t',
            [b'0', b'1', b'2'] => b'\n',
            [b'1', b'3', b'4'] => b'\\',
            _ => return Err(crate::invalid("invalid path escape in /proc")),
        };
        decoded.push(byte);
        rest = tail;
    }
    if !decoded.starts_with(b"/") {
        return Err(crate::invalid("expected an absolute /proc path"));
    }
    Ok(PathBuf::from(OsString::from_vec(decoded)))
}

pub(crate) fn can_refresh_partitions() -> io::Result<bool> {
    let status = fs::read_to_string("/proc/self/status")?;
    let field = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))
        .ok_or_else(|| {
            crate::invalid("could not read effective block administration capability")
        })?;
    let caps = u64::from_str_radix(field.trim(), 16).map_err(io::Error::other)?;
    // Linux CAP_SYS_ADMIN is required by BLKFLSBUF and BLKRRPART.
    Ok(caps & (1 << 21) != 0)
}

/// Zero a block-device range, falling back to writing the supplied zeros.
///
/// # Errors
/// Returns an ioctl error other than unsupported, or a write error.
#[expect(
    unsafe_code,
    reason = "Linux BLKZEROOUT takes an aligned two-element u64 range"
)]
pub(crate) fn zero_range(
    file: &File,
    offset: u64,
    length: u64,
    zeros: &[u8],
    loop_fixture: bool,
) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    let range = [offset, length];
    // The approved file-backed loop fixture reads punched holes as zeros. Use
    // that path in CI so the 29 GiB fixture stays sparse. USB and MMC media
    // always use explicit zeroing.
    if loop_fixture
        // SAFETY: Linux reads the two u64 values synchronously from this pointer.
        && unsafe { libc::ioctl(file.as_raw_fd(), libc::_IO(0x12, 119), range.as_ptr()) } >= 0
    {
        return Ok(());
    }
    // SAFETY: Linux reads the two u64 values synchronously from this pointer.
    let result = unsafe { libc::ioctl(file.as_raw_fd(), libc::_IO(0x12, 127), range.as_ptr()) };
    if result >= 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if matches!(
        error.raw_os_error(),
        Some(libc::ENOTTY | libc::EOPNOTSUPP | libc::ENOSYS | libc::EINVAL)
    ) {
        return file.write_all_at(zeros, offset);
    }
    Err(error)
}

/// Flush the block cache and ask Linux to refresh the partition table.
///
/// # Errors
/// Returns the flush error or a partition-table refresh that remains busy.
#[expect(
    unsafe_code,
    reason = "Linux block cache and partition ioctls take no arguments"
)]
pub fn refresh_partitions(file: &File) -> io::Result<()> {
    file.sync_all()?;
    // SAFETY: BLKFLSBUF only uses the open block descriptor.
    if unsafe { libc::ioctl(file.as_raw_fd(), libc::_IO(0x12, 97)) } < 0 {
        return Err(io::Error::last_os_error());
    }
    for attempt in 0..5 {
        // SAFETY: BLKRRPART only uses the open block descriptor.
        if unsafe { libc::ioctl(file.as_raw_fd(), libc::_IO(0x12, 95)) } >= 0 {
            // Readback uses this descriptor and does not need udev's device nodes.
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EBUSY) || attempt == 4 {
            return Err(error);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    unreachable!("the last attempt returns")
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn by_id_path_limits_the_name_to_one_component() {
        assert_eq!(
            by_id_name(Path::new("/dev/disk/by-id/usb-reader-0:1")).unwrap(),
            "usb-reader-0:1"
        );
        for path in [
            "/dev/sdc",
            "/dev/disk/by-id/../sdc",
            "/dev/disk/by-id/usb/reader",
            "/dev/disk/by-id",
        ] {
            assert!(by_id_name(Path::new(path)).is_err(), "{path}");
        }
    }

    #[test]
    fn unavailable_scsi_serial_falls_back_to_the_usb_serial() {
        let disk = Path::new("/sys/usb/scsi/block/sdc");
        let read = |path: &Path| match path.to_str().unwrap() {
            "/sys/usb/scsi/block/sdc/device/serial" => {
                Err(io::Error::from_raw_os_error(libc::ENXIO))
            }
            "/sys/usb/serial" => Ok("reader-123\n".into()),
            _ => Err(io::Error::from(io::ErrorKind::NotFound)),
        };
        assert_eq!(
            description_attribute(disk, "serial", read)
                .unwrap()
                .as_deref(),
            Some("reader-123")
        );
        assert!(
            description_attribute(disk, "serial", |_| Err(io::Error::from_raw_os_error(
                libc::ENXIO
            )))
            .unwrap()
            .is_none()
        );
        assert_eq!(
            description_attribute(disk, "serial", |_| Err(io::Error::from_raw_os_error(
                libc::EIO
            )))
            .unwrap_err()
            .raw_os_error(),
            Some(libc::EIO)
        );
    }

    #[test]
    fn parses_mounts_by_device_number_and_unescapes_paths() {
        let text = br"33 22 8:17 / /run/media/HATOS\040SD rw - vfat /dev/sdb1 rw";
        assert_eq!(
            parse_mounts(text).unwrap(),
            [(DeviceNumber(8, 17), PathBuf::from("/run/media/HATOS SD"))]
        );
        assert!(parse_mounts(b"33 22 8:invalid").is_err());
    }

    #[test]
    fn exclusive_handle_can_write_and_read_back() {
        use std::os::unix::fs::FileExt;

        let fixture = tempfile::NamedTempFile::new().unwrap();
        let handle = open_exclusive(fixture.path(), true).unwrap();
        handle.write_all_at(b"readback", 512).unwrap();
        let mut block = [0; 8];
        handle.read_exact_at(&mut block, 512).unwrap();
        assert_eq!(&block, b"readback");

        let reader = open_exclusive(fixture.path(), false).unwrap();
        reader.read_exact_at(&mut block, 512).unwrap();
        assert_eq!(&block, b"readback");
        assert_eq!(
            reader
                .write_all_at(b"changed!", 512)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EBADF)
        );
    }

    #[test]
    fn descriptor_inspection_refuses_an_open_regular_file() {
        let file = tempfile::tempfile().unwrap();
        assert_eq!(
            block_info(&file).unwrap_err().to_string(),
            "file is not a block device"
        );
    }
}
