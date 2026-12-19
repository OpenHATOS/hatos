//! Validate and extract a content-addressed application into a private directory.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions, Permissions},
    io::{self, BufRead, BufReader, Read, Seek},
    os::unix::fs::PermissionsExt,
    path::Path,
};

use flate2::bufread::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    BaseApi, Release,
    catalog::{HashingWriter, is_digest, is_id},
    ustar::{Archive, IO_BUFFER, invalid},
};

/// HATOS: Hat Rack v1 limits, raised for the measured Firefox package (specs/001-firefox-on-hatos,
/// research R14, docs/hat-rack-format.md). Keep in step with `scripts/rack_format.py`.
pub(crate) const PACKAGE_GZIP_LIMIT: u64 = 256 * 1024 * 1024;
pub(crate) const DECODED_LIMIT: u64 = 768 * 1024 * 1024;
pub(crate) const MANIFEST_LIMIT: u64 = 1024 * 1024;
/// Tar entries in one package, counting `manifest.json`.
pub(crate) const TAR_ENTRY_LIMIT: usize = 8192;
pub(crate) const MAX_PAYLOAD_ENTRIES: usize = TAR_ENTRY_LIMIT - 1;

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

/// HATOS: who made the package contents. Absent means first-party, as in v1.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Origin {
    kind: String,
    name: Option<String>,
    version: Option<String>,
    source: Option<String>,
    /// HATOS: the Unix time at which the upstream package was built (Alpine's APK build date).
    /// It is provenance, not a build timestamp, so rebuilding the same inputs gives the same bytes.
    #[serde(default)]
    built: Option<u64>,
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
    /// HATOS: required for a third-party package, which must also list `license_files`.
    #[serde(default)]
    origin: Option<Origin>,
    /// HATOS: payload files that carry the licence record of this package.
    #[serde(default)]
    license_files: Vec<String>,
}

/// Payload paths: letters, digits, dots, underscores, hyphens and `+` (upstream names such as
/// `libstdc++.so.6` need the plus sign; research R14).
pub(crate) fn valid_path(path: &str) -> bool {
    path.len() <= 240
        && path.split('/').all(|part| {
            !part.is_empty()
                && part.len() <= 100
                && !matches!(part, "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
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

/// HATOS: a third-party package must name its upstream and ship its licence record.
fn validate_origin(manifest: &Manifest) -> io::Result<()> {
    if let Some(origin) = &manifest.origin {
        match origin.kind.as_str() {
            "first-party" => {
                if origin.name.is_some()
                    || origin.version.is_some()
                    || origin.source.is_some()
                    || origin.built.is_some()
                {
                    return Err(invalid("first-party origin must not name an upstream"));
                }
            }
            "third-party" => {
                if origin
                    .built
                    .is_some_and(|built| !(1..=253_402_300_799).contains(&built))
                {
                    return Err(invalid("origin build date is out of range"));
                }
                let named = [
                    (&origin.name, 128),
                    (&origin.version, 64),
                    (&origin.source, 512),
                ]
                .iter()
                .all(|(field, limit)| {
                    field
                        .as_deref()
                        .is_some_and(|value| valid_text(value, *limit))
                });
                if !named {
                    return Err(invalid(
                        "third-party origin needs a name, version and source",
                    ));
                }
                if manifest.license_files.is_empty() {
                    return Err(invalid("third-party package needs a licence file"));
                }
            }
            _ => return Err(invalid("unknown package origin")),
        }
    }
    let files: BTreeSet<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    if manifest.license_files.len() > 64 {
        return Err(invalid("too many licence files"));
    }
    for path in &manifest.license_files {
        if !valid_path(path) || !files.contains(path.as_str()) {
            return Err(invalid("licence file is not in the payload"));
        }
    }
    Ok(())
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
        || manifest.files.len() > MAX_PAYLOAD_ENTRIES
        || (manifest.entry_points.cli.is_empty() && manifest.entry_points.wayland.is_none())
    {
        return Err(invalid("invalid manifest fields or entry count"));
    }
    validate_origin(manifest)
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

fn hash<R: Read>(reader: R) -> io::Result<String> {
    let mut writer = HashingWriter {
        inner: io::sink(),
        hash: Sha256::new(),
    };
    // HATOS: read in `IO_BUFFER` chunks; the digest is the same as with 8 KiB reads (issue #572).
    io::copy(
        &mut BufReader::with_capacity(IO_BUFFER, reader),
        &mut writer,
    )?;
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
        if !valid_mode || !seen.insert(name.to_owned()) || seen.len() > MAX_PAYLOAD_ENTRIES {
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
        if file.size > DECODED_LIMIT {
            return Err(invalid("payload file exceeds format size limit"));
        }
        total
            .checked_add(file.size.div_ceil(4096) * 4096 + 4096)
            .ok_or_else(|| invalid("payload allocation estimate overflow"))
    })?;
    Ok((manifest.entry_points, bytes))
}

fn verified_archive<R: Read + Seek>(mut file: R, release: &Release) -> io::Result<R> {
    use std::io::SeekFrom;
    let length = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(0))?;
    if !(1..=PACKAGE_GZIP_LIMIT).contains(&release.size)
        || length != release.size
        || hash(&mut file)? != release.sha256
    {
        return Err(invalid("cached package differs from its signed catalog"));
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}

fn package_archive<R: Read>(file: R) -> Archive<GzDecoder<BufReader<R>>> {
    // HATOS: the decoder's compressed input is read in `IO_BUFFER` chunks (issue #572).
    Archive::bounded(
        GzDecoder::new(BufReader::with_capacity(IO_BUFFER, file)),
        DECODED_LIMIT,
    )
}

fn read_manifest(
    archive: &mut Archive<impl Read>,
    release: &Release,
) -> io::Result<(Vec<u8>, Manifest)> {
    let size = archive.entry("manifest.json", MANIFEST_LIMIT)?;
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
    extract_package(File::open(source)?, release, stage)
}

/// Verify the package read from `file`, then stage it. The digest is checked before any byte is
/// decoded, so a tampered package never reaches the gzip or tar parsers.
fn extract_package<R: Read + Seek>(
    file: R,
    release: &Release,
    stage: &Path,
) -> io::Result<EntryPoints> {
    let mut archive = package_archive(verified_archive(file, release)?);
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
        &mut package_archive(verified_archive(File::open(source)?, release)?),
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
            if visited > MAX_PAYLOAD_ENTRIES {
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
                || hash(File::open(&path)?)? != expected.sha256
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

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::{Compression, write::GzEncoder};
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::{
        counting::{CountingReader, pseudo_random},
        support::sample_executable,
        ustar::IO_BUFFER,
    };

    const TARGET: &str = "x86_64-unknown-linux-musl";

    fn sha(contents: &[u8]) -> String {
        hex::encode(Sha256::digest(contents))
    }

    fn release_for(archive: &[u8]) -> Release {
        Release {
            id: "big".to_owned(),
            version: "1.0.0".to_owned(),
            revision: 0,
            target: TARGET.to_owned(),
            base_api: BaseApi { min: 1, max: 1 },
            data_schema: None,
            sha256: sha(archive),
            size: u64::try_from(archive.len()).expect("archive length"),
        }
    }

    fn tar_header(name: &str, mode: u32, size: usize, kind: u8) -> [u8; 512] {
        let mut header = [0; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..107].copy_from_slice(format!("{mode:07o}").as_bytes());
        header[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
        header[148..156].fill(b' ');
        header[156] = kind;
        header[257..265].copy_from_slice(b"ustar\0\x30\x30");
        let sum = header.iter().map(|byte| u32::from(*byte)).sum::<u32>();
        header[148..154].copy_from_slice(format!("{sum:06o}").as_bytes());
        header[154] = 0;
        header
    }

    /// A gzip-wrapped ustar package: `manifest.json` first, then each `(path, mode, bytes)`.
    fn package(manifest: &Value, payload: &[(String, u32, Vec<u8>)]) -> Vec<u8> {
        let manifest = manifest.to_string();
        let mut tar = Vec::new();
        tar.extend_from_slice(&tar_header("manifest.json", 0o644, manifest.len(), b'0'));
        tar.extend_from_slice(manifest.as_bytes());
        tar.resize(tar.len().next_multiple_of(512), 0);
        for (path, mode, bytes) in payload {
            tar.extend_from_slice(&tar_header(
                &format!("payload/{path}"),
                *mode,
                bytes.len(),
                b'0',
            ));
            tar.extend_from_slice(bytes);
            tar.resize(tar.len().next_multiple_of(512), 0);
        }
        tar.resize(tar.len() + 1024, 0);
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tar).expect("gzip fixture");
        encoder.finish().expect("finish gzip fixture")
    }

    /// Manifest lines for `files`, in the form Hat Rack v1 requires.
    fn file_records(files: &[(String, u32, Vec<u8>)]) -> Vec<Value> {
        files
            .iter()
            .map(|(path, mode, bytes)| {
                json!({
                    "path": path,
                    "size": bytes.len(),
                    "sha256": sha(bytes),
                    "mode": format!("{mode:04o}"),
                })
            })
            .collect()
    }

    fn manifest_with(files: &[(String, u32, Vec<u8>)], extra: Value) -> Value {
        let mut manifest = json!({
            "schema_version": 1, "id": "big", "version": "1.0.0", "revision": 0,
            "target": TARGET, "base_api": {"min": 1, "max": 1},
            "files": file_records(files),
            "entry_points": {"cli": [{"name": "big", "executable": "bin/app"}], "wayland": null},
            "licenses": "MIT", "source_revision": "fixture",
        });
        if let (Value::Object(base), Value::Object(extra)) = (&mut manifest, extra) {
            base.extend(extra);
        }
        manifest
    }

    fn app_file() -> (String, u32, Vec<u8>) {
        ("bin/app".to_owned(), 0o755, sample_executable())
    }

    fn numbered_files(count: usize) -> Vec<(String, u32, Vec<u8>)> {
        (0..count)
            .map(|index| (format!("data/f{index:05}.txt"), 0o644, b"x".to_vec()))
            .collect()
    }

    /// Decode a manifest the way `package::extract` does, then validate it.
    fn check_manifest(manifest: Value, files: &[(String, u32, Vec<u8>)]) -> io::Result<()> {
        let mut payload = files.to_vec();
        if !payload.iter().any(|(path, _, _)| path == "bin/app") {
            payload.push(app_file());
        }
        let archive = package(&manifest, &payload);
        let parsed: Manifest = serde_json::from_value(manifest).map_err(io::Error::other)?;
        validate_manifest(&parsed, &release_for(&archive))
    }

    fn third_party(extra: Value) -> Value {
        let mut origin = json!({
            "kind": "third-party",
            "name": "Mozilla Firefox ESR",
            "version": "153.8.0esr",
            "source": "alpine firefox-esr 153.8.0-r0",
        });
        if let (Value::Object(base), Value::Object(extra)) = (&mut origin, extra) {
            base.extend(extra);
        }
        json!({
            "origin": origin,
            "license_files": ["share/licenses/packages.spdx"],
        })
    }

    fn licence_file() -> (String, u32, Vec<u8>) {
        (
            "share/licenses/packages.spdx".to_owned(),
            0o644,
            b"musl MIT\n".to_vec(),
        )
    }

    #[test]
    fn plus_signs_are_valid_in_payload_names() {
        assert!(valid_path("lib/libstdc++.so.6"));
        assert!(valid_path("libexec/glycin-loaders/2+/loader.so"));
        assert!(!valid_path("lib/a b"));
        assert!(!valid_path("lib/a:b"));
        assert!(!valid_path("lib/a/../b"));
        assert!(!valid_path("lib//b"));
    }

    #[test]
    fn accepts_a_package_above_the_old_4095_entry_limit() -> io::Result<()> {
        let mut files = numbered_files(4200);
        files.push(app_file());
        let manifest = manifest_with(&files, json!({}));
        let archive = package(&manifest, &files);
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("big.tar.gz");
        fs::write(&source, &archive)?;
        let stage = temp.path().join("stage");
        fs::create_dir(&stage)?;
        extract(&source, &release_for(&archive), &stage)?;
        assert_eq!(fs::read_dir(stage.join("payload/data"))?.count(), 4200);
        assert!(stage.join("manifest.json").is_file());
        Ok(())
    }

    #[test]
    fn manifest_above_the_old_256_kib_limit_is_read() -> io::Result<()> {
        let mut files = numbered_files(4200);
        files.push(app_file());
        let manifest = manifest_with(&files, json!({}));
        assert!(manifest.to_string().len() > 256 * 1024);
        check_manifest(manifest, &files)
    }

    #[test]
    fn entry_count_limit_counts_payload_files_and_the_manifest() {
        let at_limit = numbered_files(8190);
        let mut files = at_limit.clone();
        files.push(app_file());
        assert!(check_manifest(manifest_with(&files, json!({})), &files).is_ok());

        let mut over = numbered_files(8191);
        over.push(app_file());
        assert!(check_manifest(manifest_with(&over, json!({})), &over).is_err());
    }

    #[test]
    fn first_party_manifest_without_origin_is_accepted() {
        let files = [app_file()];
        assert!(check_manifest(manifest_with(&files, json!({})), &files).is_ok());
    }

    #[test]
    fn third_party_manifest_with_origin_and_licence_is_accepted() {
        let files = [app_file(), licence_file()];
        let manifest = manifest_with(&files, third_party(json!({})));
        assert!(check_manifest(manifest, &files).is_ok());
    }

    #[test]
    fn third_party_manifest_requires_each_origin_field() {
        let files = [app_file(), licence_file()];
        for field in ["name", "version", "source"] {
            let mut origin = third_party(json!({}));
            origin["origin"].as_object_mut().unwrap().remove(field);
            let manifest = manifest_with(&files, origin);
            assert!(
                check_manifest(manifest, &files).is_err(),
                "a third-party origin without {field} was accepted"
            );
        }
    }

    #[test]
    fn third_party_manifest_requires_a_licence_file_in_the_payload() {
        let files = [app_file(), licence_file()];

        let mut without = third_party(json!({}));
        without.as_object_mut().unwrap().remove("license_files");
        assert!(check_manifest(manifest_with(&files, without), &files).is_err());

        let mut dangling = third_party(json!({}));
        dangling["license_files"] = json!(["share/licenses/missing.txt"]);
        assert!(check_manifest(manifest_with(&files, dangling), &files).is_err());
    }

    #[test]
    fn third_party_origin_records_the_upstream_build_date() {
        let files = [app_file(), licence_file()];
        let manifest = manifest_with(&files, third_party(json!({"built": 1_767_225_600_u64})));
        assert!(check_manifest(manifest, &files).is_ok());
    }

    #[test]
    fn origin_build_date_must_be_a_positive_unix_time_in_range() {
        let files = [app_file(), licence_file()];
        for built in [
            json!(0),
            json!(253_402_300_800_u64),
            json!("2026-01-01"),
            json!(-1),
        ] {
            let manifest = manifest_with(&files, third_party(json!({"built": built.clone()})));
            assert!(check_manifest(manifest, &files).is_err(), "{built}");
        }
    }

    #[test]
    fn first_party_origin_must_not_carry_a_build_date() {
        let files = [app_file()];
        let manifest = manifest_with(
            &files,
            json!({"origin": {"kind": "first-party", "built": 1_767_225_600_u64}}),
        );
        assert!(check_manifest(manifest, &files).is_err());
    }

    #[test]
    fn origin_kind_and_fields_are_checked() {
        let files = [app_file(), licence_file()];

        let mut vendored = third_party(json!({}));
        vendored["origin"]["kind"] = json!("vendored");
        assert!(check_manifest(manifest_with(&files, vendored), &files).is_err());

        let mut blank = third_party(json!({}));
        blank["origin"]["name"] = json!("   ");
        assert!(check_manifest(manifest_with(&files, blank), &files).is_err());

        let mut first_party_with_fields = third_party(json!({}));
        first_party_with_fields["origin"]["kind"] = json!("first-party");
        assert!(check_manifest(manifest_with(&files, first_party_with_fields), &files).is_err());
    }

    type Payload = Vec<(String, u32, Vec<u8>)>;

    /// A package whose data file is 3 MiB of incompressible bytes, so its I/O sizes are real.
    fn large_package() -> (Vec<u8>, Payload) {
        let blob = pseudo_random(3 * IO_BUFFER + 17, 0x1572);
        let files = vec![("data/blob.bin".to_owned(), 0o644, blob), app_file()];
        let manifest = manifest_with(&files, json!({}));
        (package(&manifest, &files), files)
    }

    #[test]
    fn hash_reads_the_package_in_megabyte_chunks() -> io::Result<()> {
        let bytes = pseudo_random(3 * IO_BUFFER + 17, 0x1573);
        let (reader, reads) = CountingReader::new(io::Cursor::new(bytes.clone()));
        assert_eq!(hash(reader)?, sha(&bytes), "the digest must not change");
        let calls = reads.calls();
        assert!(
            calls.len() <= bytes.len().div_ceil(IO_BUFFER) + 1,
            "{} reads for {} bytes: {calls:?}",
            calls.len(),
            bytes.len()
        );
        assert!(
            calls.iter().any(|(asked, _)| *asked >= IO_BUFFER),
            "no read asked for a megabyte: {calls:?}"
        );
        Ok(())
    }

    #[test]
    fn extract_reads_the_package_twice_in_megabyte_chunks() -> io::Result<()> {
        let (archive, files) = large_package();
        let temp = tempfile::tempdir()?;
        let stage = temp.path().join("stage");
        fs::create_dir(&stage)?;
        let (reader, reads) = CountingReader::new(io::Cursor::new(archive.clone()));

        extract_package(reader, &release_for(&archive), &stage)?;

        assert_eq!(fs::read(stage.join("payload/data/blob.bin"))?, files[0].2);
        assert_eq!(
            fs::read(stage.join("payload/bin/app"))?,
            sample_executable()
        );
        assert!(stage.join("manifest.json").is_file());
        // One pass checks the signed digest and one pass decodes. A third pass would be waste.
        let calls = reads.calls();
        assert!(
            reads.bytes() <= 2 * archive.len(),
            "read {} bytes of a {}-byte package",
            reads.bytes(),
            archive.len()
        );
        assert!(
            calls.len() <= 2 * (archive.len().div_ceil(IO_BUFFER) + 1),
            "{} reads of a {}-byte package",
            calls.len(),
            archive.len()
        );
        assert!(
            calls.iter().any(|(asked, _)| *asked >= IO_BUFFER),
            "no read asked for a megabyte"
        );
        Ok(())
    }

    #[test]
    fn a_tampered_package_is_rejected_before_anything_is_staged() -> io::Result<()> {
        let (archive, _) = large_package();
        let release = release_for(&archive);
        let mut tampered = archive.clone();
        let middle = tampered.len() / 2;
        tampered[middle] ^= 0x01;
        let temp = tempfile::tempdir()?;
        let stage = temp.path().join("stage");
        fs::create_dir(&stage)?;

        let error = extract_package(io::Cursor::new(tampered), &release, &stage)
            .expect_err("a tampered package must not extract");

        assert!(
            error
                .to_string()
                .contains("differs from its signed catalog"),
            "{error}"
        );
        assert!(!stage.join("payload").exists(), "nothing may be unpacked");
        Ok(())
    }
}
