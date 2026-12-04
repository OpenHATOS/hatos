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
            // HATOS: subdirectories are not supported. fatfs 0.3 writes the `.` and
            // `..` entries of a created directory with long-name entries in front,
            // which dosfstools rejects, and the Pi firmware reads this volume too.
            if name.is_empty() || name.contains('/') || name == "." || name == ".." {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "bad boot file name {name:?} (a plain file name is required; subdirectories are not supported)"
                    ),
                ));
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
    Ok(())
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
