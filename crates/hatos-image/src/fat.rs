//! FAT32 boot volume (p1) writer and reader.

use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};

use fatfs::{FatType, FileSystem, FormatVolumeOptions, FsOptions};

/// Create `out` of `bytes`, format it FAT32 with `label` (11 bytes, space
/// padded) and store `files` (`name`, source path) in the root directory.
///
/// # Errors
/// Any I/O error, a missing source file, or a volume too small for the files.
pub fn write_fat32(
    out: &Path,
    bytes: u64,
    label: &str,
    files: &[(String, PathBuf)],
) -> io::Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(out)?;
    file.set_len(bytes)?;
    let mut padded = [b' '; 11];
    let raw = label.as_bytes();
    let n = raw.len().min(11);
    padded[..n].copy_from_slice(&raw[..n]);
    let mut io = file;
    fatfs::format_volume(
        &mut io,
        FormatVolumeOptions::new()
            .fat_type(FatType::Fat32)
            .volume_label(padded),
    )?;
    io.seek(SeekFrom::Start(0))?;
    let fs = FileSystem::new(io, FsOptions::new())?;
    {
        let root = fs.root_dir();
        for (name, source) in files {
            check_boot_name(name)?;
            // Parents first, one component at a time (`create_dir` only creates its last one).
            let mut prefix = String::new();
            for part in name.split('/').take(name.matches('/').count()) {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(part);
                root.create_dir(&prefix)?;
            }
            let mut target = root.create_file(name)?;
            target.truncate()?;
            let mut input = File::open(source).map_err(|e| {
                io::Error::new(e.kind(), format!("boot file {}: {e}", source.display()))
            })?;
            io::copy(&mut input, &mut target)?;
            target.flush()?;
        }
    }
    fs.unmount()?;
    let reopened = OpenOptions::new().read(true).write(true).open(out)?;
    fix_dot_entries(&reopened)?;
    reopened.sync_all()?;
    Ok(())
}

fn bad_name(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "bad boot file name {name:?} (a relative path of plain components is required, for example `overlays/vc4.dtbo`)"
        ),
    )
}

/// Check every boot input before any work: each name is one the FAT writer
/// accepts, no name is both a file and a directory, and each source is a
/// regular file this process can open.
///
/// # Errors
/// The first bad name, name conflict, or missing, non-regular or unreadable source.
pub(crate) fn check_boot_inputs(files: &[(String, PathBuf)]) -> io::Result<()> {
    let mut dirs = std::collections::BTreeSet::new();
    for (name, path) in files {
        check_boot_name(name)?;
        let mut prefix = String::new();
        for part in name.split('/').take(name.matches('/').count()) {
            prefix.push_str(part);
            dirs.insert(fat_key(&prefix));
            prefix.push('/');
        }
        // The type is checked before the open, which would block on a FIFO.
        let why = match std::fs::metadata(path) {
            Ok(m) if !m.is_file() => "not a regular file".to_owned(),
            Ok(_) => match File::open(path) {
                Ok(mut file) => {
                    if name.eq_ignore_ascii_case("cmdline.txt") {
                        let mut text = String::new();
                        file.read_to_string(&mut text)?;
                        if text.split_ascii_whitespace().any(|word| {
                            matches!(
                                word.split('=').next(),
                                Some("hatos.disposable_vm" | "hatos.ext4.defer_checkpoint")
                            )
                        }) {
                            return Err(crate::invalid(
                                "cmdline.txt contains a disposable QEMU flag",
                            ));
                        }
                    }
                    continue;
                }

                Err(e) => e.to_string(),
            },
            Err(e) => e.to_string(),
        };
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("boot input {name}={} is not a file: {why}", path.display()),
        ));
    }
    // HATOS: FAT names compare without case, and `fatfs` refuses to make a
    // directory where a file is (or the reverse).
    if let Some((name, _)) = files.iter().find(|(n, _)| dirs.contains(&fat_key(n))) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("boot file name {name:?} is both a file and a directory"),
        ));
    }
    Ok(())
}

/// The case-folded form `fatfs` compares names in.
fn fat_key(name: &str) -> String {
    name.chars().flat_map(char::to_uppercase).collect()
}

/// A boot file name is a relative `/` path without empty, `.` or `..`
/// components, each of which `fatfs` 0.3.6 accepts as a long name.
fn check_boot_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == ".." || !fat_long_name_ok(part))
    {
        return Err(bad_name(name));
    }
    Ok(())
}

/// HATOS: the rule of `fatfs` 0.3.6 `validate_long_name` (`src/dir.rs`): at
/// most 255 bytes of ASCII letters, digits and ``$%'-_@~`!(){}. +,;=[]^#&``,
/// or characters U+0080..=U+FFFF.
fn fat_long_name_ok(part: &str) -> bool {
    part.len() <= 255
        && part.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || ('\u{80}'..='\u{FFFF}').contains(&c)
                || "$%'-_@~`!(){}. +,;=[]^#&".contains(c)
        })
}

/// HATOS: repair the `.` and `..` entries `fatfs` 0.3.6 writes.
///
/// `fatfs` stores both as long-name entries followed by a short entry (four
/// 32-byte entries), which `fsck.fat` (dosfstools) rejects and the Pi firmware's
/// reader may not accept. A directory starts with exactly `.` and `..` as plain
/// short entries, and `..` of a first-level directory points at cluster 0. This
/// finds each such directory by its distinctive first four entries and
/// rewrites them in place; the two entries it frees become deleted entries,
/// so files written after them stay reachable.
fn fix_dot_entries(file: &File) -> io::Result<()> {
    let mut bpb = [0_u8; 64];
    file.read_exact_at(&mut bpb, 0)?;
    let bytes_per_sector = u64::from(u16::from_le_bytes([bpb[11], bpb[12]]));
    let cluster_bytes = bytes_per_sector * u64::from(bpb[13]);
    let reserved = u64::from(u16::from_le_bytes([bpb[14], bpb[15]]));
    let fats = u64::from(bpb[16]);
    let fat_sectors = u64::from(u32::from_le_bytes([bpb[36], bpb[37], bpb[38], bpb[39]]));
    let root_cluster = u32::from_le_bytes([bpb[44], bpb[45], bpb[46], bpb[47]]);
    if cluster_bytes == 0 || bytes_per_sector == 0 {
        return Err(io::Error::other("not a FAT32 volume"));
    }
    // A FAT32 BPB has no fixed root directory and a zero 16-bit FAT size. `fatfs`
    // lays a volume that is too small for FAT32 out as FAT12/16 whatever type was
    // asked for; its fields are not those read below, so it is left alone.
    if bpb[17..19] != [0, 0] || bpb[22..24] != [0, 0] {
        return Ok(());
    }
    let fat_start = reserved * bytes_per_sector;
    let data_start = (reserved + fats * fat_sectors) * bytes_per_sector;
    let end = file.metadata()?.len();
    let geometry = FatGeometry {
        file,
        fat_start,
        data_start,
        cluster_bytes,
        end,
    };
    // HATOS: only the first cluster of a real subdirectory is ever rewritten;
    // file payload clusters are never scanned, whatever bytes they start with.
    for cluster in geometry.subdirectories(root_cluster)? {
        let at = geometry.cluster_offset(cluster)?;
        let mut entries = [0_u8; 128];
        file.read_exact_at(&mut entries, at)?;
        if is_fatfs_dot_block(&entries) {
            let mut fixed = [0_u8; 128];
            fixed[..32].copy_from_slice(&entries[32..64]);
            fixed[32..64].copy_from_slice(&entries[96..128]);
            // `..` of a directory directly below the root names cluster 0.
            let parent = u32::from(u16::from_le_bytes([fixed[52], fixed[53]])) << 16
                | u32::from(u16::from_le_bytes([fixed[58], fixed[59]]));
            if parent == root_cluster {
                fixed[52..54].copy_from_slice(&[0, 0]);
                fixed[58..60].copy_from_slice(&[0, 0]);
            }
            fixed[64] = 0xe5;
            fixed[96] = 0xe5;
            file.write_all_at(&fixed, at)?;
        }
    }
    Ok(())
}

/// Where the FAT and the data area lie, for walking directory chains.
struct FatGeometry<'a> {
    file: &'a File,
    fat_start: u64,
    data_start: u64,
    cluster_bytes: u64,
    end: u64,
}

impl FatGeometry<'_> {
    fn cluster_offset(&self, cluster: u32) -> io::Result<u64> {
        let at = u64::from(
            cluster
                .checked_sub(2)
                .ok_or_else(|| io::Error::other("FAT directory entry names a cluster below 2"))?,
        ) * self.cluster_bytes
            + self.data_start;
        if at + self.cluster_bytes > self.end {
            return Err(io::Error::other(
                "FAT cluster lies past the end of the volume",
            ));
        }
        Ok(at)
    }

    fn next_cluster(&self, cluster: u32) -> io::Result<Option<u32>> {
        let mut raw = [0_u8; 4];
        self.file
            .read_exact_at(&mut raw, self.fat_start + u64::from(cluster) * 4)?;
        let next = u32::from_le_bytes(raw) & 0x0fff_ffff;
        Ok((2..0x0fff_fff0).contains(&next).then_some(next))
    }

    /// The first clusters of every subdirectory below the root (not `.` or `..`).
    fn subdirectories(&self, root: u32) -> io::Result<Vec<u32>> {
        let mut found: Vec<u32> = Vec::new();
        let mut queue = vec![root];
        while let Some(dir) = queue.pop() {
            let mut cluster = Some(dir);
            let mut hops = 0_u64;
            while let Some(c) = cluster {
                hops += 1;
                if hops > self.end / self.cluster_bytes + 1 {
                    return Err(io::Error::other("FAT directory chain loops"));
                }
                let mut data = vec![0_u8; usize::try_from(self.cluster_bytes).unwrap_or(0)];
                self.file
                    .read_exact_at(&mut data, self.cluster_offset(c)?)?;
                for entry in data.as_chunks::<32>().0 {
                    if entry[0] == 0 {
                        break;
                    }
                    let is_subdir = entry[0] != 0xe5
                        && entry[11] & 0x3f != 0x0f
                        && entry[11] & 0x10 != 0
                        && !entry.starts_with(b".          ")
                        && !entry.starts_with(b"..         ");
                    if !is_subdir {
                        continue;
                    }
                    let first = u32::from(u16::from_le_bytes([entry[20], entry[21]])) << 16
                        | u32::from(u16::from_le_bytes([entry[26], entry[27]]));
                    if first >= 2 && !found.contains(&first) {
                        found.push(first);
                        queue.push(first);
                    }
                }
                cluster = self.next_cluster(c)?;
            }
        }
        Ok(found)
    }
}

/// The first four entries of a `fatfs`-created directory: a long-name entry
/// `.` (ordinal 0x41), the short `.`, a long-name entry `..` and the short `..`.
fn is_fatfs_dot_block(e: &[u8; 128]) -> bool {
    let lfn = |at: usize, ord: u8, chars: &[u8]| {
        e[at] == ord
            && e[at + 11] == 0x0f
            && e[at + 1..at + 1 + chars.len() * 2]
                .chunks(2)
                .zip(chars)
                .all(|(c, &ch)| c == [ch, 0])
    };
    lfn(0, 0x41, b".")
        && e[32..43] == *b".          "
        && e[43] == 0x10
        && lfn(64, 0x41, b"..")
        && e[96..107] == *b"..         "
        && e[107] == 0x10
}

/// A read-only, bounded view of `[offset, offset + len)` of a file for `fatfs`.
struct ReadOnlyRange<'a> {
    file: &'a File,
    offset: u64,
    len: u64,
    pos: u64,
}

impl Read for ReadOnlyRange<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.len.saturating_sub(self.pos);
        let n = usize::try_from(remaining)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let read = self.file.read_at(&mut buf[..n], self.offset + self.pos)?;
        self.pos += read as u64;
        Ok(read)
    }
}

impl Write for ReadOnlyRange<'_> {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "read-only view",
        ))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for ReadOnlyRange<'_> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let new = match from {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::End(n) => i128::from(self.len) + i128::from(n),
            SeekFrom::Current(n) => i128::from(self.pos) + i128::from(n),
        };
        let new = u64::try_from(new)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "seek before start"))?;
        self.pos = new;
        Ok(new)
    }
}

/// Read one file from the FAT32 volume at `[offset, offset + len)` of `file`,
/// without ever writing to it.
///
/// # Errors
/// Any I/O or FAT error, or a missing file.
pub fn read_fat_file(file: &File, offset: u64, len: u64, name: &str) -> io::Result<Vec<u8>> {
    let view = ReadOnlyRange {
        file,
        offset,
        len,
        pos: 0,
    };
    let fs = FileSystem::new(view, FsOptions::new().update_accessed_date(false))?;
    let mut data = Vec::new();
    let mut dir = fs.root_dir();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_some() {
            dir = dir.open_dir(part)?;
        } else {
            dir.open_file(part)?.read_to_end(&mut data)?;
        }
    }
    Ok(data)
}

/// Validate the selector role in a provisioning volume or a release bank.
pub(crate) fn check_firmware_role(
    file: &File,
    offset: u64,
    len: u64,
    role: &str,
) -> io::Result<()> {
    let cmdline = read_fat_file(file, offset, len, "cmdline.txt")?;
    let cmdline = std::str::from_utf8(&cmdline).map_err(io::Error::other)?;
    if cmdline.trim() != format!("hatos.firmware={role}") {
        return Err(crate::invalid(format!(
            "expected firmware role {role} in cmdline.txt"
        )));
    }
    Ok(())
}

/// Both banks boot the same Linux EFI image. The selector supplies the root.
pub(crate) fn check_uefi_bank(file: &File, len: u64, expected: &[u8; 32]) -> io::Result<()> {
    use sha2::{Digest, Sha256};

    let image = read_fat_file(file, 0, len, "EFI/HATOS/KERNEL.EFI")?;
    if !image.starts_with(b"MZ") || &Sha256::digest(&image)[..] != expected {
        return Err(crate::invalid("EFI bank kernel does not match --kernel"));
    }
    Ok(())
}
