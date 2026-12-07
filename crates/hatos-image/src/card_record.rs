//! Persistent owner-approved fingerprints for physical cards.

use std::{
    env,
    fs::{self, File, Permissions},
    io::{self, Write},
    os::unix::fs::{PermissionsExt, chown},
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{card_fingerprint::CardFingerprint, mbr::LayoutKind};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub(crate) device: PathBuf,
    pub(crate) image: PathBuf,
    pub(crate) generation: String,
    /// The partition layout flashed (`single` or `ab1`); cards recorded before
    /// the A/B layout existed have no such field and are `single`.
    #[serde(default = "single_layout")]
    pub(crate) layout: String,
    pub(crate) flashed_at_unix: u64,
    pub(crate) fingerprint: CardFingerprint,
}

fn single_layout() -> String {
    LayoutKind::Single.name().to_owned()
}

impl Record {
    /// The recorded layout.
    ///
    /// # Errors
    /// An unknown layout name.
    pub(crate) fn layout_kind(&self) -> io::Result<LayoutKind> {
        LayoutKind::parse(&self.layout)
    }
}

pub(crate) struct Store {
    path: PathBuf,
    owner: Option<(u32, u32)>,
}

impl Store {
    pub(crate) fn new(name: &str, explicit: Option<PathBuf>) -> io::Result<Self> {
        let (directory, owner) = match explicit {
            Some(path) => (path, None),
            None => default_directory()?,
        };
        Ok(Self {
            path: directory.join(format!("{name}.toml")),
            owner,
        })
    }

    pub(crate) fn read(&self) -> io::Result<Option<Record>> {
        match fs::read_to_string(&self.path) {
            Ok(text) => toml::from_str(&text).map(Some).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {error}", self.path.display()),
                )
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format_read_error(&self.path, &error)),
        }
    }

    pub(crate) fn prepare(&self) -> io::Result<PendingRecord<'_>> {
        let directory = self
            .path
            .parent()
            .ok_or_else(|| crate::invalid("missing record directory"))?;
        make_directory(directory, self.owner)?;
        let file = tempfile::NamedTempFile::new_in(directory)?;
        file.as_file()
            .set_permissions(Permissions::from_mode(0o600))?;
        if let Some((uid, gid)) = self.owner {
            chown_fd(file.as_file(), uid, gid)?;
        }
        Ok(PendingRecord {
            store: self,
            directory: File::open(directory)?,
            file,
        })
    }
}

pub(crate) struct PendingRecord<'a> {
    store: &'a Store,
    directory: File,
    file: tempfile::NamedTempFile,
}

impl PendingRecord<'_> {
    pub(crate) fn publish(
        mut self,
        device: PathBuf,
        image: PathBuf,
        generation: String,
        layout: LayoutKind,
        fingerprint: CardFingerprint,
    ) -> io::Result<()> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let record = Record {
            device,
            image,
            generation,
            layout: layout.name().to_owned(),
            fingerprint,
            flashed_at_unix: now.as_secs(),
        };
        let text = toml::to_string_pretty(&record).map_err(io::Error::other)?;
        self.file.write_all(text.as_bytes())?;
        self.file.as_file().sync_all()?;
        self.file.persist(&self.store.path)?;
        self.directory.sync_all()
    }
}

#[expect(
    unsafe_code,
    reason = "change ownership through the already-open record descriptor"
)]
fn chown_fd(file: &File, uid: u32, gid: u32) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the opened temporary file remains live for this call.
    if unsafe { libc::fchown(file.as_raw_fd(), uid, gid) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl Store {
    pub(crate) fn matches(
        &self,
        record: &Record,
        device: &Path,
        found: &CardFingerprint,
    ) -> io::Result<()> {
        if record.device != device {
            return Err(crate::invalid(format!(
                "fingerprint: MISMATCH device in {}",
                self.path.display()
            )));
        }
        record.fingerprint.check_exact(found)
    }
}

fn make_directory(path: &Path, owner: Option<(u32, u32)>) -> io::Result<()> {
    if path.as_os_str().is_empty() || path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        make_directory(parent, owner)?;
    }
    match fs::create_dir(path) {
        Ok(()) => {
            fs::set_permissions(path, Permissions::from_mode(0o700))?;
            if let Some((uid, gid)) = owner {
                chown(path, Some(uid), Some(gid))?;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

fn default_directory() -> io::Result<(PathBuf, Option<(u32, u32)>)> {
    if let Some(user) = env::var_os("SUDO_USER") {
        let passwd = Command::new("getent")
            .args(["passwd".as_ref(), user.as_os_str()])
            .output()?;
        if !passwd.status.success() {
            return Err(crate::invalid(
                "cannot find the invoking user's home for the card record",
            ));
        }
        let text = std::str::from_utf8(&passwd.stdout).map_err(io::Error::other)?;
        let fields: Vec<_> = text.trim_end().split(':').collect();
        let [_, _, uid, gid, _, home, _] = fields.as_slice() else {
            return Err(crate::invalid("invalid passwd response for invoking user"));
        };
        let owner = (
            uid.parse().map_err(io::Error::other)?,
            gid.parse().map_err(io::Error::other)?,
        );
        return Ok((
            Path::new(home).join(".local/state/hatos/cards"),
            Some(owner),
        ));
    }
    let state = env::var_os("XDG_STATE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .ok_or_else(|| crate::invalid("set XDG_STATE_HOME, HOME or --state-dir"))?;
    Ok((state.join("hatos/cards"), None))
}

fn format_read_error(path: &Path, error: &io::Error) -> io::Error {
    let kind = error.kind();
    let message = if kind == io::ErrorKind::PermissionDenied {
        format!(
            "cannot read card record {}: {error} (if owned by root from an earlier flash, chown or retire it before flashing)",
            path.display()
        )
    } else {
        format!("cannot read card record {}: {error}", path.display())
    };
    io::Error::new(kind, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_record_round_trips_in_private_file() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new("usb-card", Some(temp.path().join("cards"))).unwrap();
        let device = PathBuf::from("/dev/disk/by-id/usb-card");
        assert!(store.read().unwrap().is_none());
        let fingerprint = CardFingerprint {
            size_bytes: 31_914_983_424,
            logical_block: 512,
            disk_id: Some(0xa123_4567),
            parts: vec![crate::card_fingerprint::PartFingerprint {
                index: 1,
                part_type: 12,
                start_lba: 2048,
                sectors: 4096,
                filesystem: Some(crate::card_fingerprint::FsFingerprint::Fat {
                    label: "HATOS-BOOT".into(),
                    volume_id: 0x3030_cf8a,
                }),
            }],
        };
        store
            .prepare()
            .unwrap()
            .publish(
                device.clone(),
                "card.img".into(),
                "test-generation".into(),
                LayoutKind::Ab1,
                fingerprint,
            )
            .unwrap();
        let record = store.read().unwrap().unwrap();
        assert_eq!(record.layout_kind().unwrap(), LayoutKind::Ab1);
        assert_eq!(record.device, device);
        assert_eq!(record.fingerprint.disk_id, Some(0xa123_4567));
        assert_eq!(record.generation, "test-generation");
        assert_eq!(
            fs::metadata(store.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn a_record_from_before_the_ab1_layout_is_single() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new("old-card", Some(temp.path().to_path_buf())).unwrap();
        fs::write(
            &store.path,
            "device = \"/dev/disk/by-id/old-card\"\nimage = \"old.img\"\ngeneration = \"g\"\nflashed_at_unix = 1\n\n[fingerprint]\nsize_bytes = 4096\nlogical_block = 512\nparts = []\n",
        )
        .unwrap();
        let record = store.read().unwrap().unwrap();
        assert_eq!(record.layout_kind().unwrap(), LayoutKind::Single);
    }

    #[test]
    fn an_unknown_recorded_layout_is_an_error() {
        let record = Record {
            device: "d".into(),
            image: "i".into(),
            generation: "g".into(),
            layout: "ab9".into(),
            flashed_at_unix: 0,
            fingerprint: CardFingerprint {
                size_bytes: 0,
                logical_block: 512,
                disk_id: None,
                parts: Vec::new(),
            },
        };
        assert!(record.layout_kind().is_err());
    }

    #[test]
    fn read_error_names_card_record_path_and_explains_permission_denied() {
        let temp = tempfile::tempdir().unwrap();
        let cards_dir = temp.path().join("cards");
        let store = Store::new("usb-card", Some(cards_dir.clone())).unwrap();
        fs::create_dir_all(&store.path).unwrap();
        let dir_err = store.read().unwrap_err();
        let expected_path = cards_dir.join("usb-card.toml");
        assert!(
            dir_err
                .to_string()
                .contains(&expected_path.display().to_string()),
            "expected path in error: {dir_err}"
        );

        let perm_err = format_read_error(
            &expected_path,
            &io::Error::new(io::ErrorKind::PermissionDenied, "Permission denied"),
        );
        assert_eq!(perm_err.kind(), io::ErrorKind::PermissionDenied);
        let text = perm_err.to_string();
        assert!(
            text.contains(&expected_path.display().to_string()),
            "{text}"
        );
        assert!(text.contains("owned by root"), "{text}");
    }
}
