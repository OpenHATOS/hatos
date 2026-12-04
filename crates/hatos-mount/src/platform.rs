//! The real [`Platform`]: `/proc/self/mountinfo`, `/proc/swaps`, `mount(2)`
//! and `swapon(2)`. It uses only interfaces both HATOS kernels provide.

use std::{
    ffi::CString,
    fs, io,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    ptr,
};

use crate::{
    DataLayout, Entry, LayoutReport, MountState, Platform, RealLayoutFs, TmpfsDefault, check_ext4,
    ensure_layout, resolve_spec_with,
};

/// One line of `/proc/self/mountinfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountRecord {
    /// Field 1: the mount ID.
    pub id: u64,
    /// Field 2: the parent mount's ID.
    pub parent: u64,
    /// The mount as the kernel describes it.
    pub state: MountState,
    /// Field 5, unescaped.
    pub mount_point: PathBuf,
}

/// Decode the `\040`-style octal escapes of mountinfo and swaps paths.
fn unescape_bytes(b: &[u8]) -> PathBuf {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let octal = b
            .get(i + 1..i + 4)
            .filter(|d| d.iter().all(|c| (b'0'..=b'7').contains(c)));
        match (b[i], octal) {
            (b'\\', Some(d)) => {
                let v = d.iter().fold(0_u32, |acc, c| acc * 8 + u32::from(c - b'0'));
                out.push(u8::try_from(v & 0xff).unwrap_or(b'?'));
                i += 4;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    PathBuf::from(std::ffi::OsStr::from_bytes(&out))
}

fn invalid(line: &[u8], why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("mountinfo: {why}: {:?}", String::from_utf8_lossy(line)),
    )
}

fn commas(s: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(s)
        .split(',')
        .filter(|o| !o.is_empty())
        .map(str::to_owned)
        .collect()
}

fn number<T: std::str::FromStr>(field: &[u8]) -> Option<T> {
    std::str::from_utf8(field).ok()?.parse().ok()
}

/// Parse `/proc/self/mountinfo`.
///
/// # Errors
/// As [`parse_mountinfo_bytes`].
pub fn parse_mountinfo(text: &str) -> io::Result<Vec<MountRecord>> {
    parse_mountinfo_bytes(text.as_bytes())
}

/// The bytes Linux puts between fields of `/proc/self/mountinfo` and
/// `/proc/swaps`. Path fields escape exactly these (and newline and
/// backslash), so other control bytes such as `\r` are part of a path.
const FIELD_SEPARATORS: [char; 2] = [' ', '\t'];

fn is_field_separator(b: u8) -> bool {
    FIELD_SEPARATORS.contains(&char::from(b))
}

/// Parse `/proc/self/mountinfo` as bytes: the kernel prints path bytes as they
/// are (only blanks, `\\` and newlines are escaped), so a mount point need
/// not be UTF-8. Paths become `OsStr`s; the other fields are text.
///
/// # Errors
/// A line without the fixed fields, the `-` separator, numeric IDs or a
/// `major:minor`.
pub fn parse_mountinfo_bytes(text: &[u8]) -> io::Result<Vec<MountRecord>> {
    text.split(|b| *b == b'\n')
        .filter(|l| !l.trim_ascii().is_empty())
        .map(|line| {
            let f: Vec<&[u8]> = line
                .split(|b| is_field_separator(*b))
                .filter(|t| !t.is_empty())
                .collect();
            let dash = f
                .iter()
                .position(|t| *t == b"-")
                .filter(|d| *d >= 6 && f.len() >= d + 4)
                .ok_or_else(|| invalid(line, "too few fields"))?;
            let (id, parent) = number(f[0])
                .zip(number(f[1]))
                .ok_or_else(|| invalid(line, "bad mount ID"))?;
            let (major, minor) = std::str::from_utf8(f[2])
                .ok()
                .and_then(|t| t.split_once(':'))
                .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
                .ok_or_else(|| invalid(line, "bad major:minor"))?;
            Ok(MountRecord {
                id,
                parent,
                state: MountState {
                    source_dev: (major, minor),
                    root: unescape_bytes(f[3]),
                    fstype: String::from_utf8_lossy(f[dash + 1]).into_owned(),
                    mount_options: commas(f[5]),
                    super_options: commas(f[dash + 3]),
                },
                mount_point: unescape_bytes(f[4]),
            })
        })
        .collect()
}

/// The records a path lookup can reach: a mount is hidden when another mount
/// is stacked on it (same mount point, its ID as parent), when a sibling (same
/// parent) sits on a strict ancestor of its mount point (the lookup walks into
/// that sibling first; the kernel does not reparent the earlier mount), and so
/// is everything mounted below a hidden mount. A self-parented root is neither
/// its own overmount nor a sibling of its children. When IDs are not unique the
/// kernel's table is not trusted for this and every record is kept.
fn visible(records: Vec<MountRecord>) -> Vec<MountRecord> {
    let mut ids: Vec<u64> = records.iter().map(|r| r.id).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.len() != records.len() {
        return records;
    }
    let by_id = |id: u64| records.iter().find(|r| r.id == id);
    let covered = |r: &MountRecord| {
        records
            .iter()
            .any(|o| o.id != r.id && o.parent == r.id && o.mount_point == r.mount_point)
    };
    // HATOS: a later mount on an ancestor directory hides `r` from lookups.
    let overmounted = |r: &MountRecord| {
        records.iter().any(|o| {
            o.id != r.id
                && o.id != r.parent
                && o.parent == r.parent
                && o.mount_point != r.mount_point
                && r.mount_point.starts_with(&o.mount_point)
        })
    };
    // Whether the place `r` is mounted on is reachable; a stacked mount sits
    // where its parent sits. Bounded by the record count against cycles.
    let reachable = |start: &MountRecord| {
        let mut r = start;
        let mut check_cover = true;
        for _ in 0..=records.len() {
            if (check_cover && covered(r)) || overmounted(r) {
                return false;
            }
            let Some(p) = by_id(r.parent).filter(|p| p.id != r.id) else {
                return true;
            };
            check_cover = p.mount_point != r.mount_point;
            r = p;
        }
        false
    };
    records.iter().filter(|r| reachable(r)).cloned().collect()
}

#[cfg(test)]
mod visibility_tests {
    use super::{parse_mountinfo, visible};
    use std::path::Path;

    #[test]
    fn child_of_self_parented_root_is_visible() {
        let records = parse_mountinfo(
            "22 22 8:1 / / rw - ext4 /dev/root rw\n30 22 8:2 / /data rw - ext4 /dev/data rw\n",
        )
        .unwrap();
        assert!(
            visible(records)
                .iter()
                .any(|r| r.mount_point == Path::new("/data"))
        );
    }
}

/// `path` with its symlinks resolved, as the kernel resolves a mount target;
/// a path that does not exist (yet) is used as spelled.
fn resolved(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// Parse `/proc/swaps` into the active swap paths (the header is skipped).
#[must_use]
pub fn parse_swaps(text: &str) -> Vec<PathBuf> {
    parse_swaps_bytes(text.as_bytes())
}

/// [`parse_swaps`] over bytes, as the kernel writes them.
///
/// HATOS: a swap path need not be UTF-8; one such path must not stop the
/// check of every other entry.
#[must_use]
pub fn parse_swaps_bytes(text: &[u8]) -> Vec<PathBuf> {
    text.split(|b| *b == b'\n')
        .skip(1)
        .filter_map(|l| l.split(|b| is_field_separator(*b)).find(|t| !t.is_empty()))
        .map(unescape_bytes)
        .collect()
}

/// The kernel-facing [`Platform`].
#[derive(Debug, Clone)]
pub struct LinuxPlatform {
    mountinfo: PathBuf,
    swaps: PathBuf,
    sys_block: PathBuf,
    allow_regular: bool,
    dev: PathBuf,
    meminfo: PathBuf,
}

impl Default for LinuxPlatform {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxPlatform {
    /// The standard locations: `/proc/self/mountinfo`, `/proc/swaps`,
    /// `/sys/class/block` and `/dev`.
    #[must_use]
    pub fn new() -> Self {
        Self::with_paths(
            "/proc/self/mountinfo".into(),
            "/proc/swaps".into(),
            "/sys/class/block".into(),
            "/dev".into(),
        )
    }

    /// Other locations, for tests with fake trees.
    #[must_use]
    pub fn with_paths(
        mountinfo: PathBuf,
        swaps: PathBuf,
        sys_block: PathBuf,
        dev: PathBuf,
    ) -> Self {
        Self {
            mountinfo,
            swaps,
            sys_block,
            allow_regular: false,
            dev,
            meminfo: "/proc/meminfo".into(),
        }
    }

    /// Let [`Platform::check_ext4`] accept a regular file in place of a block
    /// node (its `st_rdev` is `0:0`), for tests that cannot create devices.
    #[must_use]
    pub fn with_regular_files(mut self) -> Self {
        self.allow_regular = true;
        self
    }

    /// Read the memory size from `meminfo` instead of `/proc/meminfo`.
    #[must_use]
    pub fn with_meminfo(mut self, meminfo: PathBuf) -> Self {
        self.meminfo = meminfo;
        self
    }

    /// The reachable mounts (see [`visible`]).
    fn records(&self) -> io::Result<Vec<MountRecord>> {
        // HATOS: bytes, not a String: one non-UTF-8 mount point must not stop
        // every inspection.
        parse_mountinfo_bytes(&fs::read(&self.mountinfo)?).map(visible)
    }
}

/// The `sys_block/NAME` directory whose `dev` attribute reads `major:minor`.
fn sysfs_entry(sys_block: &Path, major: u32, minor: u32) -> io::Result<PathBuf> {
    let want = format!("{major}:{minor}");
    for entry in fs::read_dir(sys_block)? {
        let dir = entry?.path();
        if fs::read_to_string(dir.join("dev")).is_ok_and(|d| d.trim() == want) {
            return Ok(dir);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("no {} entry has dev {want}", sys_block.display()),
    ))
}

fn cstring(p: &[u8]) -> io::Result<CString> {
    CString::new(p).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))
}

/// `mount(2)` with optional data.
#[expect(unsafe_code, reason = "mount(2) has no safe std wrapper")]
fn sys_mount(
    source: &CString,
    target: &CString,
    fstype: &CString,
    flags: libc::c_ulong,
    data: Option<&CString>,
) -> io::Result<()> {
    let data_ptr = data.map_or(ptr::null(), |d| d.as_ptr().cast());
    // SAFETY: all pointers come from live `CString`s that outlive the call
    // and are NUL-terminated; `data` is null or a NUL-terminated string.
    let rc = unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            fstype.as_ptr(),
            flags,
            data_ptr,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// One `mount(2)` call of a [`mount_plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MountCall {
    pub fstype: String,
    pub flags: libc::c_ulong,
    pub data: Option<String>,
}

/// The `mount(2)` sequence for an entry.
///
/// An ordinary mount passes every per-mount flag (`MS_RDONLY`, `MS_NOATIME`,
/// `MS_NOSUID`, `MS_NODEV`, `MS_NOEXEC`) in its one call. A bind ignores those
/// at creation and inherits the source mount's flags, so a second
/// `MS_BIND | MS_REMOUNT` call always sets exactly the requested flags. Linux
/// keeps the inherited atime mode on a remount that names none, so the call
/// always names one: `MS_NOATIME` when requested, else `MS_RELATIME` (the
/// default of an ordinary mount). That clears a `noatime` inherited from `/data`.
pub(crate) fn mount_plan(entry: &Entry) -> Vec<MountCall> {
    // HATOS: per-mount flags are applied to every mount, not just to remounted binds.
    let per_mount = entry.flags & !libc::MS_BIND;
    let data = (!entry.data.is_empty()).then(|| entry.data.clone());
    if entry.flags & libc::MS_BIND == 0 {
        return vec![MountCall {
            fstype: entry.fstype.clone(),
            flags: per_mount,
            data,
        }];
    }
    // HATOS: name the atime mode; Linux preserves the source's when none is given.
    let atime = if per_mount & libc::MS_NOATIME == 0 {
        libc::MS_RELATIME
    } else {
        0
    };
    vec![
        MountCall {
            fstype: entry.fstype.clone(),
            flags: libc::MS_BIND,
            data,
        },
        MountCall {
            fstype: entry.fstype.clone(),
            flags: libc::MS_BIND | libc::MS_REMOUNT | per_mount | atime,
            data: None,
        },
    ]
}

/// The kernel calls [`mount_entry`] makes; [`KernelSys`] is the real one.
pub(crate) trait MountSys {
    fn mount(&mut self, source: &Path, target: &Path, call: &MountCall) -> io::Result<()>;
    fn umount(&mut self, target: &Path) -> io::Result<()>;
}

pub(crate) struct KernelSys;

impl MountSys for KernelSys {
    fn mount(&mut self, source: &Path, target: &Path, call: &MountCall) -> io::Result<()> {
        let data = call
            .data
            .as_deref()
            .map(|d| cstring(d.as_bytes()))
            .transpose()?;
        sys_mount(
            &cstring(source.as_os_str().as_bytes())?,
            &cstring(target.as_os_str().as_bytes())?,
            &cstring(call.fstype.as_bytes())?,
            call.flags,
            data.as_ref(),
        )
    }

    fn umount(&mut self, target: &Path) -> io::Result<()> {
        sys_umount(&cstring(target.as_os_str().as_bytes())?)
    }
}

/// Run the plan. When a later call (the bind's flag remount) fails, the mount
/// the first call installed is removed again, so the next run does not find a
/// half-configured bind and report a conflict.
pub(crate) fn mount_entry(sys: &mut impl MountSys, source: &Path, entry: &Entry) -> io::Result<()> {
    let mut plan = mount_plan(entry).into_iter();
    if let Some(first) = plan.next() {
        sys.mount(source, &entry.target, &first)?;
    }
    for call in plan {
        if let Err(e) = sys.mount(source, &entry.target, &call) {
            // HATOS: undo the new bind; a failed flag change must not leave it behind.
            return Err(match sys.umount(&entry.target) {
                Ok(()) => e,
                Err(u) => io::Error::new(
                    e.kind(),
                    format!("{e}; and removing the new mount failed: {u}"),
                ),
            });
        }
    }
    Ok(())
}

/// `MemTotal` from `/proc/meminfo` text, in kB.
fn mem_total_kb(meminfo: &str) -> Option<u64> {
    meminfo.lines().find_map(|l| {
        let rest = l.strip_prefix("MemTotal:")?;
        rest.trim().strip_suffix("kB")?.trim().parse().ok()
    })
}

#[expect(unsafe_code, reason = "sysconf(3) has no safe std wrapper")]
fn page_size() -> u64 {
    // SAFETY: sysconf takes no pointers and only reads a constant.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    u64::try_from(size).unwrap_or(0)
}

/// `umount2(2)` without flags.
#[expect(unsafe_code, reason = "umount2(2) has no safe std wrapper")]
fn sys_umount(target: &CString) -> io::Result<()> {
    // SAFETY: `target` is a live NUL-terminated string for the duration of the call.
    let rc = unsafe { libc::umount2(target.as_ptr(), 0) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// `swapon(2)` without flags.
#[expect(unsafe_code, reason = "swapon(2) has no safe std wrapper")]
fn sys_swapon(dev: &CString) -> io::Result<()> {
    // SAFETY: `dev` is a live NUL-terminated string for the duration of the call.
    let rc = unsafe { libc::swapon(dev.as_ptr(), 0) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

impl Platform for LinuxPlatform {
    fn mounted(&self, target: &Path) -> io::Result<Option<MountState>> {
        // HATOS: Linux mounts on the resolved directory and lists that.
        let target = resolved(target);
        Ok(self
            .records()?
            .into_iter()
            .rev()
            .find(|r| r.mount_point == target)
            .map(|r| r.state))
    }

    fn path_backing(&self, path: &Path) -> io::Result<MountState> {
        let path = &resolved(path);
        let records = self.records()?;
        // Later lines are mounted later; among equal depths the last wins.
        let best = records
            .iter()
            .filter(|r| path.starts_with(&r.mount_point))
            .reduce(|a, b| {
                if b.mount_point.components().count() >= a.mount_point.components().count() {
                    b
                } else {
                    a
                }
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no mount backs {}", path.display()),
                )
            })?;
        let mut state = best.state.clone();
        if let Ok(below) = path.strip_prefix(&best.mount_point) {
            state.root = state.root.join(below);
        }
        Ok(state)
    }

    fn rdev(&self, dev: &Path) -> io::Result<(u32, u32)> {
        let rdev = fs::metadata(dev)?.rdev();
        Ok((libc::major(rdev), libc::minor(rdev)))
    }

    fn mkdir_all(&mut self, p: &Path) -> io::Result<()> {
        fs::create_dir_all(p)
    }

    fn mount(&mut self, source: &Path, entry: &Entry) -> io::Result<()> {
        mount_entry(&mut KernelSys, source, entry)
    }

    fn swap_active(&self, dev: &Path) -> io::Result<bool> {
        let active = parse_swaps_bytes(&fs::read(&self.swaps)?);
        let real = fs::canonicalize(dev).unwrap_or_else(|_| dev.to_owned());
        Ok(active
            .iter()
            .any(|a| a == dev || a == &real || fs::canonicalize(a).is_ok_and(|c| c == real)))
    }

    fn swapon(&mut self, dev: &Path) -> io::Result<()> {
        sys_swapon(&cstring(dev.as_os_str().as_bytes())?)
    }

    fn resolve(&self, spec: &str) -> io::Result<PathBuf> {
        resolve_spec_with(spec, &self.sys_block, &self.dev, self.allow_regular)
    }

    fn check_ext4(
        &mut self,
        dev: &Path,
        expected_label: Option<&str>,
        readonly: bool,
    ) -> io::Result<()> {
        // HATOS: open without blocking (a FIFO would wait for a writer), then
        // require a block node before reading anything from it.
        let mut file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(dev)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", dev.display())))?;
        let meta = file.metadata()?;
        let kind = meta.file_type();
        if !(kind.is_block_device() || (self.allow_regular && kind.is_file())) {
            return Err(io::Error::other(format!(
                "{} is not a block device",
                dev.display()
            )));
        }
        // HATOS: identify the device by the opened node's st_rdev, matched
        // against /sys/class/block/*/dev (the interface both kernels expose),
        // not by the node's file name.
        let rdev = meta.rdev();
        let size_file =
            sysfs_entry(&self.sys_block, libc::major(rdev), libc::minor(rdev))?.join("size");
        let sectors: u64 = fs::read_to_string(&size_file)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", size_file.display())))?
            .trim()
            .parse()
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: not a number", size_file.display()),
                )
            })?;
        check_ext4(
            &mut file,
            sectors.saturating_mul(512),
            expected_label,
            readonly,
        )?;
        Ok(())
    }

    fn ensure_layout(&mut self, root: &Path, layout: &DataLayout) -> io::Result<LayoutReport> {
        ensure_layout(root, layout, &mut RealLayoutFs)
    }

    fn tmpfs_default(&self) -> io::Result<Option<TmpfsDefault>> {
        let text = match fs::read_to_string(&self.meminfo) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let page_size = page_size();
        Ok(mem_total_kb(&text)
            .and_then(|kb| kb.checked_mul(1024))
            .filter(|_| page_size > 0)
            .map(|bytes| TmpfsDefault {
                page_size,
                max_pages: bytes / page_size / 2,
            }))
    }
}
