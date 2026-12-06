//! Pure-Rust FAT32 first-boot customization injector for HATOS media.
//!
//! Injects opt-in customization settings into the FAT32 boot partition (either
//! MBR partition 1 of a full HATOS SD image or a standalone FAT32 volume):
//!
//! - Updates `cmdline.txt` (preserving existing kernel arguments while
//!   setting `hatos.target=` and/or `hatos.hostname=`).
//! - Writes `hatos-imager.toml` containing non-secret provisioning metadata
//!   and any explicitly selected SSH public key (rejecting private keys).

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

use fatfs::{FileSystem, FsOptions};
use serde::{Deserialize, Serialize};

use crate::{
    ImagerError, Result,
    plan::{Customization, KernelVariant},
};

/// Filename written to the FAT32 boot volume with first-boot metadata.
pub const PROVISIONING_FILENAME: &str = "hatos-imager.toml";
/// Kernel command line file on the Raspberry Pi / HATOS FAT32 boot volume.
pub const CMDLINE_FILENAME: &str = "cmdline.txt";

/// Summary of changes applied to a FAT32 boot partition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomizationReport {
    /// Byte offset of the modified FAT32 partition within the image/device.
    pub partition_offset: u64,
    /// Updated `cmdline.txt` contents, if `cmdline.txt` was updated.
    pub cmdline: Option<String>,
    /// Whether `hatos-imager.toml` was written to the boot partition.
    pub wrote_provisioning_file: bool,
    /// Whether an SSH public key was embedded from an explicit user path.
    pub embedded_ssh_public_key: bool,
}

#[derive(Debug, Serialize)]
struct BootProvisioningManifest {
    schema_version: u32,
    hostname: Option<String>,
    boot_target: Option<String>,
    wifi_ssid: Option<String>,
    kernel_variant: KernelVariant,
    ssh_authorized_key: Option<String>,
}

/// Return `true` when `customization` contains at least one non-default setting.
#[must_use]
pub fn has_customizations(customization: &Customization) -> bool {
    customization.hostname.is_some()
        || customization.ssh_authorized_key_path.is_some()
        || customization.wifi_ssid.is_some()
        || customization.boot_target.is_some()
        || customization.kernel_variant != KernelVariant::Hatos
}

/// Validate and load an SSH public key file, rejecting private keys or empty files.
///
/// # Errors
/// Returns [`ImagerError::InvalidInput`] if the file cannot be read, is empty,
/// appears to be a private key, or does not start with a recognized SSH public
/// key algorithm prefix.
pub fn load_ssh_public_key(path: &Path) -> Result<String> {
    let text = fs::read_to_string(path).map_err(|err| {
        ImagerError::InvalidInput(format!(
            "cannot read SSH public key {}: {err}",
            path.display()
        ))
    })?;
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .ok_or_else(|| {
            ImagerError::InvalidInput(format!("SSH public key {} is empty", path.display()))
        })?;
    if line.contains("PRIVATE KEY") {
        return Err(ImagerError::InvalidInput(format!(
            "refusing to embed private key from {} — provide a .pub public key file",
            path.display()
        )));
    }
    let valid_prefix = line.starts_with("ssh-ed25519 ")
        || line.starts_with("ssh-rsa ")
        || line.starts_with("ecdsa-sha2-")
        || line.starts_with("sk-ssh-ed25519@openssh.com ")
        || line.starts_with("sk-ecdsa-sha2-nistp256@openssh.com ");
    if !valid_prefix {
        return Err(ImagerError::InvalidInput(format!(
            "unrecognized SSH public key format in {}",
            path.display()
        )));
    }
    Ok(line.to_owned())
}

/// Merge `hatos.target=` and `hatos.hostname=` parameters into an existing
/// single-line `cmdline.txt` string without duplicating keys.
#[must_use]
pub fn merge_cmdline(existing: &str, customization: &Customization) -> String {
    let mut tokens: Vec<String> = existing.split_whitespace().map(ToOwned::to_owned).collect();

    if let Some(target) = &customization.boot_target {
        upsert_kv(&mut tokens, "hatos.target=", target);
    }
    if let Some(hostname) = &customization.hostname {
        upsert_kv(&mut tokens, "hatos.hostname=", hostname);
    }

    let mut joined = tokens.join(" ");
    joined.push('\n');
    joined
}

fn upsert_kv(tokens: &mut Vec<String>, prefix: &str, value: &str) {
    let entry = format!("{prefix}{value}");
    if let Some(slot) = tokens.iter_mut().find(|token| token.starts_with(prefix)) {
        *slot = entry;
    } else {
        tokens.push(entry);
    }
}

/// Inject `customization` into the FAT32 boot partition of `image_or_device`.
///
/// Automatically detects whether `image_or_device` has an MBR partition table
/// with a FAT32 LBA partition 1 (the standard HATOS SD image layout) or is a
/// standalone FAT32 volume.
///
/// # Errors
/// Returns an error if the image cannot be opened, no valid FAT32 boot volume
/// is found, an SSH key path fails validation, or FAT32 writing fails.
pub fn apply_customization(
    image_or_device: &Path,
    customization: &Customization,
) -> Result<CustomizationReport> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(image_or_device)?;
    apply_customization_to_file(&mut file, customization)
}

/// Inject `customization` into the FAT32 boot partition through an already-open
/// read/write `File` descriptor without reopening by path.
///
/// # Errors
/// Returns an error if validation fails, no valid FAT32 boot volume is found,
/// or FAT32 writing/syncing fails.
pub fn apply_customization_to_file(
    file: &mut File,
    customization: &Customization,
) -> Result<CustomizationReport> {
    let ssh_authorized_key = customization
        .ssh_authorized_key_path
        .as_deref()
        .map(load_ssh_public_key)
        .transpose()?;

    if let Some(hostname) = &customization.hostname {
        validate_hostname(hostname)?;
    }

    let total_len = stream_capacity(file)?;
    let (offset, len) = locate_fat32_partition(file, total_len)?;

    let cloned = file.try_clone()?;
    let slice = SliceStream::new(cloned, offset, len)?;
    let fs = FileSystem::new(slice, FsOptions::new()).map_err(|err| {
        ImagerError::InvalidInput(format!(
            "failed to open FAT32 boot partition at offset {offset}: {err}"
        ))
    })?;

    let mut updated_cmdline = None;
    {
        let root = fs.root_dir();

        if customization.boot_target.is_some() || customization.hostname.is_some() {
            let existing = match root.open_file(CMDLINE_FILENAME) {
                Ok(mut f) => {
                    let mut buf = String::new();
                    f.read_to_string(&mut buf)?;
                    buf
                }
                Err(_) => String::new(),
            };
            let merged = merge_cmdline(&existing, customization);
            let mut cmdline_file = root.create_file(CMDLINE_FILENAME)?;
            cmdline_file.truncate()?;
            cmdline_file.write_all(merged.as_bytes())?;
            cmdline_file.flush()?;
            updated_cmdline = Some(merged);
        }

        let manifest = BootProvisioningManifest {
            schema_version: 1,
            hostname: customization.hostname.clone(),
            boot_target: customization.boot_target.clone(),
            wifi_ssid: customization.wifi_ssid.clone(),
            kernel_variant: customization.kernel_variant,
            ssh_authorized_key: ssh_authorized_key.clone(),
        };
        let toml_text = toml::to_string_pretty(&manifest).map_err(|err| {
            ImagerError::InvalidInput(format!("failed to serialize provisioning TOML: {err}"))
        })?;
        let mut prov_file = root.create_file(PROVISIONING_FILENAME)?;
        prov_file.truncate()?;
        prov_file.write_all(toml_text.as_bytes())?;
        prov_file.flush()?;
    }

    fs.unmount()?;
    file.sync_all()?;

    Ok(CustomizationReport {
        partition_offset: offset,
        cmdline: updated_cmdline,
        wrote_provisioning_file: true,
        embedded_ssh_public_key: ssh_authorized_key.is_some(),
    })
}

fn validate_hostname(hostname: &str) -> Result<()> {
    let valid = !hostname.is_empty()
        && hostname.len() <= 63
        && !hostname.starts_with('-')
        && !hostname.ends_with('-')
        && hostname
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !valid {
        return Err(ImagerError::InvalidInput(format!(
            "invalid hostname {hostname:?} (use 1-63 ASCII letters, digits, or hyphens)"
        )));
    }
    Ok(())
}

fn locate_fat32_partition(file: &mut File, total_len: u64) -> Result<(u64, u64)> {
    let mut sector0 = [0_u8; 512];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut sector0)?;

    // Check for HATOS / standard MBR with a FAT32 LBA partition 1 (type 0x0C).
    if let Some((offset, len)) = decode_mbr_p1_fat32(&sector0)
        && offset + len <= total_len
    {
        return Ok((offset, len));
    }

    // Fallback: standalone FAT32 volume starting at offset 0.
    if &sector0[82..90] == b"FAT32   " {
        return Ok((0, total_len));
    }

    Err(ImagerError::InvalidInput(
        "no FAT32 boot partition found in image (expected MBR partition 1 or standalone FAT32)"
            .into(),
    ))
}

fn decode_mbr_p1_fat32(sector0: &[u8; 512]) -> Option<(u64, u64)> {
    if sector0[510] != 0x55 || sector0[511] != 0xaa {
        return None;
    }
    let entry = &sector0[446..462];
    let part_type = entry[4];
    if part_type != 0x0c && part_type != 0x0b {
        return None;
    }
    let start_lba = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]);
    let sector_count = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]);
    if start_lba == 0 || sector_count == 0 {
        return None;
    }
    Some((u64::from(start_lba) * 512, u64::from(sector_count) * 512))
}

fn stream_capacity(file: &mut File) -> io::Result<u64> {
    let meta_len = file.metadata()?.len();
    if meta_len > 0 {
        return Ok(meta_len);
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(info) = hatos_image::card_sys::block_info(file)
            && info.size_bytes > 0
        {
            return Ok(info.size_bytes);
        }
    }
    file.seek(SeekFrom::End(0))
}

/// Bounded `Read + Write + Seek` window over a partition inside a larger file.
struct SliceStream {
    inner: File,
    base: u64,
    len: u64,
    pos: u64,
}

impl SliceStream {
    fn new(mut inner: File, base: u64, len: u64) -> io::Result<Self> {
        inner.seek(SeekFrom::Start(base))?;
        Ok(Self {
            inner,
            base,
            len,
            pos: 0,
        })
    }
}

impl Read for SliceStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.len.saturating_sub(self.pos);
        if remaining == 0 {
            return Ok(0);
        }
        let max_len = usize::try_from(remaining).map_or(buf.len(), |rem| rem.min(buf.len()));
        let n = self.inner.read(&mut buf[..max_len])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Write for SliceStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let remaining = self.len.saturating_sub(self.pos);
        if remaining == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "write past end of FAT32 partition window",
            ));
        }
        let max_len = usize::try_from(remaining).map_or(buf.len(), |rem| rem.min(buf.len()));
        let n = self.inner.write(&buf[..max_len])?;
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Seek for SliceStream {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let target: i128 = match style {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::End(delta) => i128::from(self.len) + i128::from(delta),
            SeekFrom::Current(delta) => i128::from(self.pos) + i128::from(delta),
        };
        if target < 0 || target > i128::from(self.len) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek outside FAT32 partition window",
            ));
        }
        let new_pos = u64::try_from(target)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "seek offset out of range"))?;
        self.inner.seek(SeekFrom::Start(self.base + new_pos))?;
        self.pos = new_pos;
        Ok(new_pos)
    }
}
