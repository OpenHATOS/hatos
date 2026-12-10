//! Validate and extract a content-addressed application into a private directory.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions, Permissions},
    io::{self, BufRead, BufReader, Read},
    os::unix::fs::PermissionsExt,
    path::Path,
};

use flate2::bufread::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    BaseApi, Release,
    catalog::{HashingWriter, is_digest, is_id},
    ustar::{Archive, invalid},
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CliEntry {
    pub name: String,
    pub executable: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WaylandEntry {
    pub name: String,
    pub executable: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EntryPoints {
    pub cli: Vec<CliEntry>,
    pub wayland: Option<WaylandEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PayloadFile {
    path: String,
    size: u64,
    sha256: String,
    mode: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    id: String,
    version: String,
    revision: u32,
    target: String,
    base_api: BaseApi,
    #[serde(default)]
    data_schema: Option<std::num::NonZeroU32>,
    files: Vec<PayloadFile>,
    entry_points: EntryPoints,
    licenses: String,
    source_revision: String,
}

pub(crate) fn valid_path(path: &str) -> bool {
    path.len() <= 240
        && path.split('/').all(|part| {
            !part.is_empty()
                && part.len() <= 100
                && !matches!(part, "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

fn mode(value: &str) -> io::Result<u32> {
    match value {
        "0644" => Ok(0o644),
        "0755" => Ok(0o755),
        _ => Err(invalid("unsupported payload file mode")),
    }
}

fn valid_text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

fn validate_manifest(manifest: &Manifest, release: &Release) -> io::Result<()> {
    if manifest.schema_version != 1
        || manifest.id != release.id
        || manifest.version != release.version
        || manifest.revision != release.revision
        || manifest.target != release.target
        || manifest.base_api != release.base_api
        || manifest.data_schema != release.data_schema
    {
        return Err(invalid(
            "package manifest does not match the signed release",
        ));
    }
    if !valid_text(&manifest.licenses, 4096)
        || !valid_text(&manifest.source_revision, 256)
        || manifest.entry_points.cli.len() > 32
        || manifest.files.len() > 4095
        || (manifest.entry_points.cli.is_empty() && manifest.entry_points.wayland.is_none())
    {
        return Err(invalid("invalid manifest fields or entry count"));
    }
    Ok(())
}

fn check_elf(path: &Path) -> io::Result<()> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(path)?;
    let mut elf = [0; 64];
    file.read_exact(&mut elf)?;
    if &elf[..7] != b"\x7fELF\x02\x01\x01"
        || !matches!(u16::from_le_bytes([elf[16], elf[17]]), 2 | 3)
        || u16::from_le_bytes([elf[18], elf[19]]) != 62
        || u32::from_le_bytes(elf[20..24].try_into().map_err(io::Error::other)?) != 1
    {
        return Err(invalid("entry point is not an x86-64 ELF executable"));
    }
    let start = u64::from_le_bytes(elf[32..40].try_into().map_err(io::Error::other)?);
    let count = u16::from_le_bytes([elf[56], elf[57]]);
    let length = file.metadata()?.len();
    if u16::from_le_bytes([elf[54], elf[55]]) != 56
        || !(1..=1024).contains(&count)
        || start < 64
        || start
            .checked_add(u64::from(count) * 56)
            .is_none_or(|end| end > length)
    {
        return Err(invalid("invalid ELF program headers"));
    }
    file.seek(SeekFrom::Start(start))?;
    let mut load = false;
    let mut dynamic = None;
    for _ in 0..count {
        let mut header = [0; 56];
        file.read_exact(&mut header)?;
        let kind = u32::from_le_bytes(header[..4].try_into().map_err(io::Error::other)?);
        match kind {
            1 if header[4] & 1 != 0 => load = true,
            2 => {
                let offset =
                    u64::from_le_bytes(header[8..16].try_into().map_err(io::Error::other)?);
                let size = u64::from_le_bytes(header[32..40].try_into().map_err(io::Error::other)?);
                if dynamic.replace((offset, size)).is_some() {
                    return Err(invalid("duplicate ELF dynamic segment"));
                }
            }
            3 => return Err(invalid("app requires an external ELF interpreter")),
            _ => {}
        }
    }
    if !load {
        return Err(invalid("missing executable ELF segment"));
    }
    if let Some((offset, size)) = dynamic {
        if size % 16 != 0 || offset.checked_add(size).is_none_or(|end| end > length) {
            return Err(invalid("invalid ELF dynamic segment"));
        }
        file.seek(SeekFrom::Start(offset))?;
        for _ in 0..size / 16 {
            let mut entry = [0; 16];
            file.read_exact(&mut entry)?;
            match u64::from_le_bytes(entry[..8].try_into().map_err(io::Error::other)?) {
                0 => break,
                1 => return Err(invalid("app requires an external ELF library")),
                _ => {}
            }
        }
    }
    Ok(())
}

fn check_entry_points(
    manifest: &Manifest,
    payload: &Path,
    files: &BTreeMap<&str, &PayloadFile>,
) -> io::Result<()> {
    let check = |executable: &str| {
        if files
            .get(executable)
            .is_none_or(|entry| entry.mode != "0755")
        {
            return Err(invalid("entry point must name an executable payload file"));
        }
        check_elf(&payload.join(executable))
    };
    let mut names = BTreeSet::new();
    for entry in &manifest.entry_points.cli {
        if !is_id(&entry.name) || entry.name == "rack" || !names.insert(&entry.name) {
            return Err(invalid("invalid or duplicate CLI command name"));
        }
        check(&entry.executable)?;
    }
    if let Some(entry) = &manifest.entry_points.wayland {
        if !valid_text(&entry.name, 128) {
            return Err(invalid("invalid Wayland application label"));
        }
        check(&entry.executable)?;
    }
    Ok(())
}

fn hash(file: &mut File) -> io::Result<String> {
    let mut writer = HashingWriter {
        inner: io::sink(),
        hash: Sha256::new(),
    };
    io::copy(file, &mut writer)?;
    Ok(hex::encode(writer.hash.finalize()))
}

fn sync_dirs(path: &Path) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_dirs(&entry.path())?;
        }
    }
    File::open(path)?.sync_all()
}

fn unpack<R: Read>(
    archive: &mut Archive<R>,
    payload: &Path,
    files: &BTreeMap<&str, &PayloadFile>,
) -> io::Result<()> {
    let mut seen = BTreeSet::new();
    let mut regular_files = 0;
    while let Some(entry) = archive.next_entry()? {
        let valid_mode = if entry.directory {
            entry.mode <= 0o777
        } else {
            true
        };
        let name = if entry.directory {
            entry.name.strip_suffix('/').unwrap_or(&entry.name)
        } else {
            &entry.name
        };
        if !valid_mode || !seen.insert(name.to_owned()) || seen.len() > 4095 {
            return Err(invalid("invalid or duplicate payload header"));
        }
        if entry.directory && name == "payload" && entry.size == 0 {
            continue;
        }
        let path = name
            .strip_prefix("payload/")
            .filter(|p| valid_path(p))
            .ok_or_else(|| invalid("invalid payload path"))?;
        let target = payload.join(path);
        if entry.directory && entry.size == 0 {
            fs::create_dir_all(target)?;
            continue;
        }
        let expected = files
            .get(path)
            .ok_or_else(|| invalid("unlisted payload file"))?;
        let expected_mode = mode(&expected.mode)?;
        if entry.directory || entry.size != expected.size || entry.mode != u64::from(expected_mode)
        {
            return Err(invalid(
                "payload file size, kind or mode does not match manifest",
            ));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)?;
        let mut writer = HashingWriter {
            inner: file,
            hash: Sha256::new(),
        };
        archive.contents(&mut writer, entry.size)?;
        if hex::encode(writer.hash.finalize()) != expected.sha256 {
            return Err(invalid("extracted payload digest does not match manifest"));
        }
        writer
            .inner
            .set_permissions(Permissions::from_mode(expected_mode))?;
        writer.inner.sync_all()?;
        regular_files += 1;
    }
    if regular_files != files.len() {
        return Err(invalid("package is missing declared payload files"));
    }
    Ok(())
}

pub(crate) fn preview(source: &Path, release: &Release) -> io::Result<(EntryPoints, u64)> {
    let (_, manifest) = read_manifest(&mut package_archive(File::open(source)?), release)?;
    let bytes = manifest.files.iter().try_fold(8192_u64, |total, file| {
        if file.size > 256 * 1024 * 1024 {
            return Err(invalid("payload file exceeds format size limit"));
        }
        total
            .checked_add(file.size.div_ceil(4096) * 4096 + 4096)
            .ok_or_else(|| invalid("payload allocation estimate overflow"))
    })?;
    Ok((manifest.entry_points, bytes))
}

fn verified_archive(source: &Path, release: &Release) -> io::Result<File> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(source)?;
    if !(1..=64 * 1024 * 1024).contains(&release.size)
        || file.metadata()?.len() != release.size
        || hash(&mut file)? != release.sha256
    {
        return Err(invalid("cached package differs from its signed catalog"));
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}

fn package_archive(file: File) -> Archive<GzDecoder<BufReader<File>>> {
    Archive::bounded(GzDecoder::new(BufReader::new(file)), 256 * 1024 * 1024)
}

fn read_manifest(
    archive: &mut Archive<impl Read>,
    release: &Release,
) -> io::Result<(Vec<u8>, Manifest)> {
    let size = archive.entry("manifest.json", 256 * 1024)?;
    let mut raw = Vec::new();
    archive.contents(&mut raw, size)?;
    let manifest: Manifest = serde_json::from_slice(&raw).map_err(io::Error::other)?;
    validate_manifest(&manifest, release)?;
    Ok((raw, manifest))
}

/// Verify and stage the signed archive in an empty manager-owned directory.
///
/// # Errors
///
/// Returns invalid-data errors for format or identity mismatches and propagates I/O errors.
pub fn extract(source: &Path, release: &Release, stage: &Path) -> io::Result<EntryPoints> {
    let mut archive = package_archive(verified_archive(source, release)?);
    let (raw, manifest) = read_manifest(&mut archive, release)?;
    let mut files = BTreeMap::new();
    for entry in &manifest.files {
        if !valid_path(&entry.path)
            || !is_digest(&entry.sha256)
            || files.insert(entry.path.as_str(), entry).is_some()
        {
            return Err(invalid("invalid or duplicate manifest file"));
        }
        mode(&entry.mode)?;
    }
    let payload = stage.join("payload");
    fs::create_dir(&payload)?;
    unpack(&mut archive, &payload, &files)?;
    if !archive
        .finish_padding()?
        .into_inner()
        .fill_buf()?
        .is_empty()
    {
        return Err(invalid("trailing data after the gzip member"));
    }
    check_entry_points(&manifest, &payload, &files)?;
    let mut saved = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(stage.join("manifest.json"))?;
    io::copy(&mut raw.as_slice(), &mut saved)?;
    saved.sync_all()?;
    sync_dirs(stage)?;
    Ok(manifest.entry_points)
}

pub(crate) fn verify_installed(
    source: &Path,
    release: &Release,
    object: &Path,
    entries: &EntryPoints,
) -> io::Result<()> {
    let payload = object.join("payload");
    if !object.symlink_metadata()?.is_dir() || !payload.symlink_metadata()?.is_dir() {
        return Err(invalid("expected an installed payload directory"));
    }
    let (raw, manifest) = read_manifest(
        &mut package_archive(verified_archive(source, release)?),
        release,
    )?;
    let saved = object.join("manifest.json");
    if !saved.symlink_metadata()?.is_file()
        || saved.metadata()?.len() != raw.len() as u64
        || fs::read(saved)? != raw
        || &manifest.entry_points != entries
    {
        return Err(invalid(
            "installed metadata differs from the package manifest",
        ));
    }
    let mut expected: BTreeMap<_, _> = manifest
        .files
        .iter()
        .map(|entry| (payload.join(&entry.path), entry))
        .collect();
    let mut directories = vec![payload];
    let mut visited = 0;
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            visited += 1;
            if visited > 4095 {
                return Err(invalid("installed payload exceeds the entry limit"));
            }
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                directories.push(path);
                continue;
            }
            let expected = expected.remove(&path).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unexpected payload entry {}", path.display()),
                )
            })?;
            let meta = entry.metadata()?;
            if !kind.is_file()
                || meta.len() != expected.size
                || meta.permissions().mode() & 0o7777 != mode(&expected.mode)?
                || hash(&mut File::open(&path)?)? != expected.sha256
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("payload differs at {}", path.display()),
                ));
            }
        }
    }
    if let Some((path, _)) = expected.first_key_value() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("missing payload file {}", path.display()),
        ));
    }
    Ok(())
}
