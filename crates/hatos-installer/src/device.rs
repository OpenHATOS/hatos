//! Choose a whole namespace from sysfs. Hold it exclusively across confirmation.
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disk {
    pub name: String,
    pub model: String,
    pub serial: String,
    pub sectors: u64,
    dev: String,
    sequence: u64,
}

fn namespace(name: &str) -> bool {
    name.strip_prefix("nvme")
        .and_then(|s| s.strip_suffix("n1"))
        .is_some_and(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit()))
}

impl Disk {
    pub fn path(&self) -> PathBuf {
        Path::new("/dev").join(&self.name)
    }

    fn read(root: &Path, name: String) -> Result<Self> {
        let base = root.join(&name);
        let field = |key: &str| -> Result<String> {
            let value = fs::read_to_string(base.join(key))
                .with_context(|| format!("reading {name}/{key}"))?;
            let value = value.trim();
            ensure!(
                !value.is_empty() && !value.chars().any(char::is_control),
                "invalid {name}/{key}"
            );
            Ok(value.to_owned())
        };
        ensure!(
            field("queue/logical_block_size")? == "512",
            "{name} needs 512-byte sectors"
        );
        ensure!(field("ro")? == "0", "{name} is read-only");
        Ok(Self {
            model: field("device/model")?,
            serial: field("device/serial")?,
            sectors: field("size")?.parse()?,
            dev: field("dev")?,
            sequence: field("diskseq")?.parse()?,
            name,
        })
    }

    pub fn open(&self) -> Result<File> {
        let file = OpenOptions::new()
            .write(true)
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_EXCL)
            .open(self.path())
            .context("cannot claim the selected disk exclusively")?;
        let meta = file.metadata()?;
        let dev = format!("{}:{}", libc::major(meta.rdev()), libc::minor(meta.rdev()));
        ensure!(
            meta.file_type().is_block_device() && self.dev == dev,
            "device does not match selected namespace"
        );
        self.verify(Path::new("/sys/block"))?;
        Ok(file)
    }
    pub fn verify(&self, root: &Path) -> Result<()> {
        ensure!(
            self == &Self::read(root, self.name.clone())?,
            "target changed; refusing to install"
        );
        Ok(())
    }
}

/// A missing target can still be enumerating. Never substitute another drive.
pub fn scan(root: &Path, target: Option<&str>) -> Result<Option<Disk>> {
    let mut selected = None;
    for entry in fs::read_dir(root)? {
        let name = entry?.file_name();
        let Some(name) = name.to_str().filter(|name| namespace(name)) else {
            continue;
        };
        if target.is_some_and(|path| path.strip_prefix("/dev/") != Some(name)) {
            continue;
        }
        ensure!(
            selected.is_none(),
            "select exactly one NVMe disk with hatos.installer.target=/dev/nvme0n1"
        );
        selected = Some(name.to_owned());
    }
    selected.map(|name| Disk::read(root, name)).transpose()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    pub fn disk() -> Disk {
        Disk {
            name: "nvme0n1".into(),
            model: "Example".into(),
            serial: "ABC".into(),
            sectors: 30_000_000,
            dev: "259:0".into(),
            sequence: 12,
        }
    }
    #[test]
    fn refuses_replacement_and_incompatible_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for name in ["nvme0n1p1", "nvme1n2", "sda", "nvmen1", "nvmeXn1"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        assert_eq!(scan(root, None).unwrap(), None);
        let target = Some("/dev/nvme0n1");
        let other = root.join("nvme1n1");
        fs::create_dir_all(other.join("queue")).unwrap();
        fs::write(other.join("queue/logical_block_size"), "4096").unwrap();
        assert_eq!(scan(root, target).unwrap(), None);
        let base = root.join("nvme0n1");
        fs::create_dir_all(base.join("device")).unwrap();
        fs::create_dir_all(base.join("queue")).unwrap();
        for (k, v) in [
            ("dev", "259:0"),
            ("size", "30000000"),
            ("diskseq", "12"),
            ("device/model", "Example  \n"),
            ("device/serial", "ABC"),
            ("queue/logical_block_size", "512"),
            ("ro", "0"),
        ] {
            fs::write(base.join(k), v).unwrap();
        }
        assert!(scan(root, None).is_err());
        assert_eq!(scan(root, target).unwrap(), Some(disk()));
        assert!(scan(root, Some("/dev/nvme1n1")).is_err());
        fs::remove_dir_all(other).unwrap();
        assert_eq!(scan(root, None).unwrap(), Some(disk()));
        disk().verify(root).unwrap();
        fs::write(base.join("diskseq"), "13").unwrap();
        assert!(disk().verify(root).is_err());
        fs::write(base.join("ro"), "1").unwrap();
        assert!(scan(root, target).is_err());
        fs::write(base.join("ro"), "0").unwrap();
        fs::write(base.join("queue/logical_block_size"), "4096").unwrap();
        assert!(scan(root, target).is_err());
    }
}
