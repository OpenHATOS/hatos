//! An in-memory platform that mimics the kernel's mountinfo bookkeeping.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

use crate::{DataLayout, Entry, LayoutReport, MountState, Platform};

pub const ROOT_DEV: (u32, u32) = (179, 2);
pub const DATA_DEV: (u32, u32) = (179, 4);
pub const BOOT_DEV: (u32, u32) = (179, 1);
pub const SWAP_DEV: (u32, u32) = (179, 3);

#[derive(Default)]
pub struct Fake {
    pub mounts: BTreeMap<PathBuf, MountState>,
    pub labels: BTreeMap<String, PathBuf>,
    pub rdevs: BTreeMap<PathBuf, (u32, u32)>,
    pub swaps: BTreeSet<PathBuf>,
    /// Errors returned by `mount` for a target.
    pub mount_errors: BTreeMap<PathBuf, i32>,
    pub swapon_error: Option<i32>,
    /// Targets whose superblock check refuses.
    pub refuse: BTreeSet<PathBuf>,
    pub inspect_error: bool,
    pub layout_error: bool,
    /// When set, the superblock check is the real one on this platform.
    pub real_check: Option<crate::LinuxPlatform>,
    /// What `tmpfs_default` reports (`None`: unknown).
    pub tmpfs_default: Option<crate::TmpfsDefault>,
    pub calls: Vec<String>,
}

impl Fake {
    /// A booted system: `/` mounted, the four partitions present.
    pub fn booted() -> Self {
        let mut f = Self::default();
        f.mounts.insert(
            "/".into(),
            state(ROOT_DEV, "/", "ext4", &["ro", "noatime"], &["ro"]),
        );
        for (label, dev, node) in [
            ("HATOS-BOOT", BOOT_DEV, "/dev/mmcblk0p1"),
            ("hatos-data", DATA_DEV, "/dev/mmcblk0p4"),
            ("hatos-swap", SWAP_DEV, "/dev/mmcblk0p3"),
        ] {
            f.labels.insert(format!("LABEL={label}"), node.into());
            f.rdevs.insert(node.into(), dev);
        }
        f
    }

    pub fn count(&self, prefix: &str) -> usize {
        self.calls.iter().filter(|c| c.starts_with(prefix)).count()
    }

    pub fn index(&self, call: &str) -> usize {
        self.calls
            .iter()
            .position(|c| c == call)
            .unwrap_or_else(|| panic!("{call} not in {:?}", self.calls))
    }
}

pub fn state(
    dev: (u32, u32),
    root: &str,
    fstype: &str,
    mount: &[&str],
    sup: &[&str],
) -> MountState {
    MountState {
        source_dev: dev,
        root: root.into(),
        fstype: fstype.into(),
        mount_options: mount.iter().map(|s| (*s).to_owned()).collect(),
        super_options: sup.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn names(entry: &Entry) -> Vec<String> {
    let mut v = vec![
        if entry.flags & libc::MS_RDONLY != 0 {
            "ro"
        } else {
            "rw"
        }
        .to_owned(),
    ];
    for (bit, n) in [
        (libc::MS_NOSUID, "nosuid"),
        (libc::MS_NODEV, "nodev"),
        (libc::MS_NOEXEC, "noexec"),
        (libc::MS_NOATIME, "noatime"),
    ] {
        if entry.flags & bit != 0 {
            v.push(n.to_owned());
        }
    }
    v
}

fn size_kib(data: &str) -> Vec<String> {
    // The kernel shows `size=256m` as `size=262144k`.
    data.split(',')
        .filter(|s| !s.is_empty())
        .map(
            |o| match o.strip_prefix("size=").and_then(|v| v.strip_suffix('m')) {
                Some(m) => format!("size={}k", m.parse::<u64>().unwrap() * 1024),
                None => o.to_owned(),
            },
        )
        .collect()
}

impl Platform for Fake {
    fn mounted(&self, target: &Path) -> io::Result<Option<MountState>> {
        if self.inspect_error {
            return Err(io::Error::other("mountinfo unreadable"));
        }
        Ok(self.mounts.get(target).cloned())
    }

    fn path_backing(&self, path: &Path) -> io::Result<MountState> {
        let (mp, st) = self
            .mounts
            .iter()
            .filter(|(mp, _)| path.starts_with(mp))
            .max_by_key(|(mp, _)| mp.components().count())
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let mut st = st.clone();
        st.root = st.root.join(path.strip_prefix(mp).unwrap());
        Ok(st)
    }

    fn rdev(&self, dev: &Path) -> io::Result<(u32, u32)> {
        self.rdevs
            .get(dev)
            .copied()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn mkdir_all(&mut self, p: &Path) -> io::Result<()> {
        self.calls.push(format!("mkdir {}", p.display()));
        Ok(())
    }

    fn mount(&mut self, source: &Path, entry: &Entry) -> io::Result<()> {
        self.calls.push(format!(
            "mount {} {}",
            source.display(),
            entry.target.display()
        ));
        if let Some(errno) = self.mount_errors.get(&entry.target) {
            return Err(io::Error::from_raw_os_error(*errno));
        }
        let st = if entry.flags & libc::MS_BIND != 0 {
            let mut st = self.path_backing(source)?;
            st.mount_options = names(entry);
            st
        } else if entry.fstype == "tmpfs" {
            state(
                (0, 45),
                "/",
                "tmpfs",
                &names(entry).iter().map(String::as_str).collect::<Vec<_>>(),
                &size_kib(&entry.data)
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
            )
        } else {
            state(
                self.rdev(source)?,
                "/",
                &entry.fstype,
                &names(entry).iter().map(String::as_str).collect::<Vec<_>>(),
                &["rw"],
            )
        };
        self.mounts.insert(entry.target.clone(), st);
        Ok(())
    }

    fn swap_active(&self, dev: &Path) -> io::Result<bool> {
        Ok(self.swaps.contains(dev))
    }

    fn swapon(&mut self, dev: &Path) -> io::Result<()> {
        self.calls.push(format!("swapon {}", dev.display()));
        if let Some(errno) = self.swapon_error {
            return Err(io::Error::from_raw_os_error(errno));
        }
        self.swaps.insert(dev.to_owned());
        Ok(())
    }

    fn resolve(&self, spec: &str) -> io::Result<PathBuf> {
        if spec.starts_with("/dev/") || (self.real_check.is_some() && spec.starts_with('/')) {
            return Ok(spec.into());
        }
        self.labels.get(spec).cloned().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("no partition for {spec}"))
        })
    }

    fn check_ext4(&mut self, dev: &Path, label: Option<&str>, readonly: bool) -> io::Result<()> {
        self.calls.push(format!(
            "check {} {} ro={readonly}",
            dev.display(),
            label.unwrap_or("-")
        ));
        if let Some(real) = &mut self.real_check {
            return real.check_ext4(dev, label, readonly);
        }
        if self.refuse.contains(dev) {
            return Err(io::Error::other("HATOS mount: refused"));
        }
        Ok(())
    }

    fn ensure_layout(&mut self, root: &Path, layout: &DataLayout) -> io::Result<LayoutReport> {
        self.calls.push(format!("layout {}", root.display()));
        if self.layout_error {
            return Err(io::Error::other("layout write failed"));
        }
        Ok(LayoutReport {
            created: layout.dirs.iter().map(|d| d.path.clone()).take(2).collect(),
            version: layout.version,
        })
    }

    fn tmpfs_default(&self) -> io::Result<Option<crate::TmpfsDefault>> {
        Ok(self.tmpfs_default)
    }
}
