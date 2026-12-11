//! Minimal `newc` (SVR4 portable ASCII) CPIO archive reader for embedded initramfs images.

const MAGIC_NEWC: &[u8; 6] = b"070701";
const HEADER_LEN: usize = 110;
const TRAILER_NAME: &str = "TRAILER!!!";

/// A single decoded entry from a `newc` CPIO archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpioEntry<'a> {
    pub path: &'a str,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev_major: u32,
    pub rdev_minor: u32,
    pub data: &'a [u8],
}

/// Errors encountered while decoding a CPIO archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpioError {
    Truncated,
    BadMagic,
    BadHex,
    InvalidUtf8,
    MissingExecutableInit,
    InvalidInitElf,
    ExtractionFailed,
}

/// Iterator over entries in a `newc` CPIO byte slice.
pub struct CpioIter<'a> {
    bytes: &'a [u8],
    offset: usize,
    done: bool,
    trailer: bool,
}

/// Create an iterator over entries in a `newc` CPIO archive.
#[must_use]
pub const fn iter(bytes: &[u8]) -> CpioIter<'_> {
    CpioIter {
        bytes,
        offset: 0,
        done: false,
        trailer: false,
    }
}

/// Validate every entry and require an explicit trailer.
///
/// # Errors
/// Returns an error for malformed or incomplete archives.
pub fn validate(bytes: &[u8]) -> Result<(), CpioError> {
    let mut entries = iter(bytes);
    for entry in entries.by_ref() {
        entry?;
    }
    if entries.trailer {
        Ok(())
    } else {
        Err(CpioError::Truncated)
    }
}

/// Validate a downloaded archive and require an executable regular `/init`.
///
/// # Errors
/// Returns an error for malformed archives or a missing executable init.
pub fn validate_boot_archive(bytes: &[u8]) -> Result<(), CpioError> {
    prepare_boot_archive(bytes, None).map(|_| ())
}

/// Extract and validate a boot archive, returning the filesystem for reuse.
///
/// # Errors
/// Returns an error if parsing, extraction, or the final init check fails.
pub fn prepare_boot_archive(
    bytes: &[u8],
    max_bytes: Option<u64>,
) -> Result<(crate::vfs::MemFs, usize), CpioError> {
    validate(bytes)?;
    let mut fs = crate::vfs::MemFs::new(1, 0x8584_58f6, max_bytes);
    let count = fs.unpack_cpio_strict(bytes)?;
    check_init(fs, count)
}

/// Load an embedded archive without copying unmodified regular-file contents.
///
/// # Errors
/// Returns an error for malformed archives or a missing executable init.
pub fn prepare_embedded_boot_archive(
    bytes: &'static [u8],
) -> Result<(crate::vfs::MemFs, usize), CpioError> {
    validate(bytes)?;
    let mut fs = crate::vfs::MemFs::new(1, 0x8584_58f6, None);
    let count = fs.unpack_cpio_embedded(bytes)?;
    check_init(fs, count)
}

fn check_init(
    mut fs: crate::vfs::MemFs,
    count: usize,
) -> Result<(crate::vfs::MemFs, usize), CpioError> {
    let stat = fs.lookup_nofollow("/init").and_then(|id| fs.stat(id));
    if stat.is_ok_and(|stat| stat.st_mode & 0o170_000 == 0o100_000 && stat.st_mode & 0o111 != 0) {
        fs.clear_byte_limit();
        Ok((fs, count))
    } else {
        Err(CpioError::MissingExecutableInit)
    }
}

/// Extract, validate, and verify that `/init` is a usable static ELF64 binary for `machine`.
///
/// # Errors
/// Returns an error if parsing, extraction, init permissions, or ELF validation fails.
pub fn prepare_verified_boot_archive(
    bytes: &[u8],
    max_bytes: Option<u64>,
    machine: crate::elf::Machine,
) -> Result<(crate::vfs::MemFs, usize), CpioError> {
    validate(bytes)?;
    let mut fs = crate::vfs::MemFs::new(1, 0x8584_58f6, max_bytes);
    let count = fs.unpack_cpio_strict(bytes)?;
    let init_id = fs
        .lookup_nofollow("/init")
        .map_err(|_| CpioError::MissingExecutableInit)?;
    let stat = fs
        .stat(init_id)
        .map_err(|_| CpioError::MissingExecutableInit)?;
    if stat.st_mode & 0o170_000 != 0o100_000 || stat.st_mode & 0o111 == 0 {
        return Err(CpioError::MissingExecutableInit);
    }
    let Some(crate::vfs::InodeKind::File(init_bytes)) = fs.inode(init_id).map(|i| &i.kind) else {
        return Err(CpioError::MissingExecutableInit);
    };
    crate::elf::parse_for_machine(init_bytes, machine).map_err(|_| CpioError::InvalidInitElf)?;
    fs.clear_byte_limit();
    Ok((fs, count))
}

const fn align4(value: usize) -> usize {
    (value + 3) & !3
}

fn parse_hex_u32(slice: &[u8]) -> Result<u32, CpioError> {
    if slice.len() != 8 {
        return Err(CpioError::BadHex);
    }
    let mut value = 0u32;
    for &byte in slice {
        let digit = match byte {
            b'0'..=b'9' => u32::from(byte - b'0'),
            b'a'..=b'f' => u32::from(byte - b'a') + 10,
            b'A'..=b'F' => u32::from(byte - b'A') + 10,
            _ => return Err(CpioError::BadHex),
        };
        value = (value << 4) | digit;
    }
    Ok(value)
}

/// Returns the offset of the first nonzero word at or after `offset`.
fn skip_padding(bytes: &[u8], mut offset: usize) -> usize {
    while bytes.get(offset..offset + 4) == Some(&[0; 4]) {
        offset += 4;
    }
    offset
}

impl<'a> Iterator for CpioIter<'a> {
    type Item = Result<CpioEntry<'a>, CpioError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done || self.offset >= self.bytes.len() {
            return None;
        }
        // Zero words between entries are padding (Linux accepts them too). The
        // HATOS packer uses them to start file data on a page boundary.
        self.offset = skip_padding(self.bytes, self.offset);
        let Some(header) = self.bytes.get(self.offset..self.offset + HEADER_LEN) else {
            self.done = true;
            return Some(Err(CpioError::Truncated));
        };
        if &header[0..6] != MAGIC_NEWC {
            self.done = true;
            return Some(Err(CpioError::BadMagic));
        }

        let mode = match parse_hex_u32(&header[14..22]) {
            Ok(v) => v,
            Err(e) => {
                self.done = true;
                return Some(Err(e));
            }
        };
        let uid = match parse_hex_u32(&header[22..30]) {
            Ok(v) => v,
            Err(e) => {
                self.done = true;
                return Some(Err(e));
            }
        };
        let gid = match parse_hex_u32(&header[30..38]) {
            Ok(v) => v,
            Err(e) => {
                self.done = true;
                return Some(Err(e));
            }
        };
        let filesize = match parse_hex_u32(&header[54..62]) {
            Ok(v) => v as usize,
            Err(e) => {
                self.done = true;
                return Some(Err(e));
            }
        };
        let rdev_major = match parse_hex_u32(&header[78..86]) {
            Ok(v) => v,
            Err(e) => {
                self.done = true;
                return Some(Err(e));
            }
        };
        let rdev_minor = match parse_hex_u32(&header[86..94]) {
            Ok(v) => v,
            Err(e) => {
                self.done = true;
                return Some(Err(e));
            }
        };
        let namesize = match parse_hex_u32(&header[94..102]) {
            Ok(v) => v as usize,
            Err(e) => {
                self.done = true;
                return Some(Err(e));
            }
        };

        let name_start = self.offset + HEADER_LEN;
        let Some(name_end) = name_start.checked_add(namesize) else {
            self.done = true;
            return Some(Err(CpioError::Truncated));
        };
        let Some(raw_name) = self.bytes.get(name_start..name_end) else {
            self.done = true;
            return Some(Err(CpioError::Truncated));
        };
        let trimmed_name = raw_name.strip_suffix(&[0]).unwrap_or(raw_name);
        let Ok(path) = core::str::from_utf8(trimmed_name) else {
            self.done = true;
            return Some(Err(CpioError::InvalidUtf8));
        };

        let data_start = align4(name_end);
        let Some(data_end) = data_start.checked_add(filesize) else {
            self.done = true;
            return Some(Err(CpioError::Truncated));
        };
        let Some(data) = self.bytes.get(data_start..data_end) else {
            self.done = true;
            return Some(Err(CpioError::Truncated));
        };

        self.offset = align4(data_end);
        if path == TRAILER_NAME {
            self.trailer = true;
            self.done = true;
            return None;
        }

        Some(Ok(CpioEntry {
            path,
            mode,
            uid,
            gid,
            rdev_major,
            rdev_minor,
            data,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_entry(out: &mut Vec<u8>, name: &str, mode: u32, data: &[u8]) {
        let name_bytes = name.as_bytes();
        let namesize = name_bytes.len() + 1;
        let header = format!(
            "070701{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}",
            1u32,
            mode,
            0u32,
            0u32,
            1u32,
            0u32,
            data.len(),
            0u32,
            0u32,
            0u32,
            0u32,
            namesize,
            0u32
        );
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(name_bytes);
        out.push(0);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        out.extend_from_slice(data);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }

    #[test]
    fn ram_filesystem_preserves_archive_uid_and_gid() {
        let mut bytes = Vec::new();
        push_entry(&mut bytes, "home", 0o040_700, &[]);
        bytes[22..38].copy_from_slice(b"000003e9000004d2");
        push_entry(&mut bytes, TRAILER_NAME, 0, &[]);
        for unpack in [
            crate::vfs::MemFs::unpack_cpio,
            crate::vfs::MemFs::unpack_cpio_strict,
        ] {
            let mut fs = crate::vfs::MemFs::new(1, 0, None);
            unpack(&mut fs, &bytes).unwrap();
            let stat = fs.stat(fs.lookup("/home").unwrap()).unwrap();
            assert_eq!((stat.st_uid, stat.st_gid), (1001, 1234));
        }
    }

    #[test]
    fn rejected_download_falls_back_to_tolerant_local_archive() {
        let mut download = Vec::new();
        push_entry(&mut download, "init", 0o100_755, b"test");
        push_entry(&mut download, TRAILER_NAME, 0, &[]);
        let mut local = Vec::new();
        push_entry(&mut local, "init", 0o100_755, b"local");
        push_entry(&mut local, "bad-link", 0o120_777, &[0xff]);
        push_entry(&mut local, TRAILER_NAME, 0, &[]);
        assert_eq!(
            prepare_boot_archive(&local, None).err(),
            Some(CpioError::InvalidUtf8)
        );
        let prepared = prepare_boot_archive(&download, Some(3)).ok();
        let (fs, _) = prepared.unwrap_or_else(|| {
            let mut fs = crate::vfs::MemFs::new(1, 0x8584_58f6, None);
            let count = fs.unpack_cpio(&local).unwrap();
            (fs, count)
        });
        assert!(fs.lookup("/init").is_ok());
        assert!(fs.lookup_nofollow("/bad-link").is_err());
    }

    #[test]
    fn zero_words_between_entries_are_padding() {
        let mut bytes = Vec::new();
        push_entry(&mut bytes, "init", 0o100_755, b"test");
        bytes.extend_from_slice(&[0; 4096]);
        push_entry(&mut bytes, "etc", 0o040_755, &[]);
        push_entry(&mut bytes, TRAILER_NAME, 0, &[]);
        assert_eq!(validate(&bytes), Ok(()));
        let mut fs = crate::vfs::MemFs::new(1, 0, None);
        crate::vfs::MemFs::unpack_cpio_strict(&mut fs, &bytes).unwrap();
        assert!(fs.lookup("/init").is_ok() && fs.lookup("/etc").is_ok());

        // Padding that runs to the end of the archive hides the trailer.
        let mut cut = Vec::new();
        push_entry(&mut cut, "init", 0o100_755, b"test");
        cut.extend_from_slice(&[0; 64]);
        assert_eq!(validate(&cut), Err(CpioError::Truncated));
    }

    #[test]
    fn validation_requires_complete_archive_and_trailer() {
        let mut bytes = Vec::new();
        push_entry(&mut bytes, "init", 0o100_755, b"test");
        assert_eq!(validate(&bytes), Err(CpioError::Truncated));
        push_entry(&mut bytes, "TRAILER!!!", 0, b"");
        assert_eq!(validate(&bytes), Ok(()));
        assert!(validate(&bytes[..bytes.len() - 8]).is_err());
    }

    #[test]
    fn embedded_file_keeps_archive_bytes_until_written() {
        use crate::vfs::InodeKind;
        use std::{borrow::Cow, sync::OnceLock};

        static ARCHIVE: OnceLock<Vec<u8>> = OnceLock::new();
        let archive = ARCHIVE.get_or_init(|| {
            let mut archive = Vec::new();
            push_entry(&mut archive, "init", 0o100_755, b"test");
            push_entry(&mut archive, TRAILER_NAME, 0, &[]);
            archive
        });
        let original = iter(archive).next().unwrap().unwrap().data;
        let (mut fs, _) = prepare_embedded_boot_archive(archive).unwrap();
        let id = fs.lookup("/init").unwrap();
        assert!(matches!(&fs.inode(id).unwrap().kind,
            InodeKind::File(Cow::Borrowed(bytes)) if core::ptr::eq(*bytes, original)));
        fs.truncate(id, 3).unwrap();
        assert!(matches!(&fs.inode(id).unwrap().kind,
            InodeKind::File(Cow::Borrowed(bytes)) if *bytes == b"tes"));
        assert_eq!(fs.write_at(id, 1, b"X"), Ok(1));
        let mut result = [0; 3];
        assert_eq!(fs.read_at(id, 0, &mut result), Ok(3));
        assert_eq!(&result, b"tXs");
        assert_eq!(original, b"test");
    }

    #[test]
    fn boot_archive_requires_executable_init() {
        let mut bytes = Vec::new();
        push_entry(&mut bytes, "init", 0o100_644, b"test");
        push_entry(&mut bytes, TRAILER_NAME, 0, &[]);
        assert_eq!(
            validate_boot_archive(&bytes),
            Err(CpioError::MissingExecutableInit)
        );
        let mut good = Vec::new();
        push_entry(&mut good, "./init", 0o100_755, b"test");
        push_entry(&mut good, TRAILER_NAME, 0, &[]);
        assert_eq!(validate_boot_archive(&good), Ok(()));
        assert!(matches!(
            prepare_boot_archive(&good, Some(3)),
            Err(CpioError::ExtractionFailed)
        ));
        let (mut fs, _) = prepare_boot_archive(&good, Some(4)).unwrap();
        let init = fs.lookup("/init").unwrap();
        assert_eq!(fs.write_at(init, 4, b"more"), Ok(4));
        for mode in [0o040_755, 0o120_777, 0o020_600] {
            let mut bad = Vec::new();
            push_entry(&mut bad, "init", 0o100_755, b"test");
            push_entry(&mut bad, "init/child", mode, b"target");
            push_entry(&mut bad, TRAILER_NAME, 0, &[]);
            assert!(matches!(
                prepare_boot_archive(&bad, Some(64)),
                Err(CpioError::ExtractionFailed)
            ));
        }
        let mut alias = Vec::new();
        push_entry(&mut alias, "/./init", 0o100_755, b"test");
        push_entry(&mut alias, TRAILER_NAME, 0, &[]);
        assert_eq!(validate_boot_archive(&alias), Ok(()));
        let mut replaced = Vec::new();
        push_entry(&mut replaced, "init", 0o100_755, b"test");
        push_entry(&mut replaced, "/./init", 0o100_644, b"");
        push_entry(&mut replaced, TRAILER_NAME, 0, &[]);
        assert_eq!(
            validate_boot_archive(&replaced),
            Err(CpioError::MissingExecutableInit)
        );
        let mut symlink_parent = Vec::new();
        push_entry(&mut symlink_parent, "init", 0o100_755, b"test");
        push_entry(&mut symlink_parent, "alias", 0o120_777, b"/");
        push_entry(&mut symlink_parent, "alias/init", 0o100_644, b"");
        push_entry(&mut symlink_parent, TRAILER_NAME, 0, &[]);
        assert_eq!(
            validate_boot_archive(&symlink_parent),
            Err(CpioError::MissingExecutableInit)
        );
        assert!(validate_boot_archive(&good[..good.len() - 8]).is_err());
    }

    #[test]
    fn decodes_entries_until_trailer() {
        let mut archive = Vec::new();
        push_entry(&mut archive, "bin", 0o040_755, &[]);
        push_entry(
            &mut archive,
            "etc/hosts",
            0o100_644,
            b"127.0.0.1 localhost\n",
        );
        push_entry(&mut archive, TRAILER_NAME, 0, &[]);

        let entries: Vec<_> = iter(&archive)
            .collect::<Result<_, _>>()
            .expect("valid cpio");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "bin");
        assert_eq!(entries[0].mode, 0o040_755);
        assert_eq!(entries[1].path, "etc/hosts");
        assert_eq!(entries[1].data, b"127.0.0.1 localhost\n");
    }

    #[test]
    fn rejects_invalid_magic() {
        let bad = [b'x'; HEADER_LEN];
        assert_eq!(iter(&bad).next(), Some(Err(CpioError::BadMagic)));
    }

    fn minimal_elf(machine: crate::elf::Machine) -> Vec<u8> {
        let mut buf = vec![0u8; 256];
        buf[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        buf[4] = 2; // ELFCLASS64
        buf[5] = 1; // ELFDATA2LSB
        buf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        buf[18..20].copy_from_slice(&(machine as u16).to_le_bytes());
        buf[24..32].copy_from_slice(&0x40_1000u64.to_le_bytes());
        buf[32..40].copy_from_slice(&64u64.to_le_bytes());
        buf[54..56].copy_from_slice(&56u16.to_le_bytes());
        buf[56..58].copy_from_slice(&1u16.to_le_bytes());
        buf[64..68].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        buf[68..72].copy_from_slice(&5u32.to_le_bytes()); // PF_R | PF_X
        buf[80..88].copy_from_slice(&0x40_0000u64.to_le_bytes());
        buf[96..104].copy_from_slice(&200u64.to_le_bytes());
        buf[104..112].copy_from_slice(&0x2000u64.to_le_bytes());
        buf
    }

    #[test]
    fn verified_boot_archive_checks_elf_architecture_and_capacity() {
        let mut valid = Vec::new();
        push_entry(
            &mut valid,
            "init",
            0o100_755,
            &minimal_elf(crate::elf::Machine::Aarch64),
        );
        push_entry(&mut valid, TRAILER_NAME, 0, &[]);
        assert!(
            prepare_verified_boot_archive(&valid, Some(1024), crate::elf::Machine::Aarch64).is_ok()
        );
        assert!(matches!(
            prepare_verified_boot_archive(&valid, Some(64), crate::elf::Machine::Aarch64),
            Err(CpioError::ExtractionFailed)
        ));
        assert!(matches!(
            prepare_verified_boot_archive(&valid, Some(1024), crate::elf::Machine::X86_64),
            Err(CpioError::InvalidInitElf)
        ));

        let mut script = Vec::new();
        push_entry(&mut script, "init", 0o100_755, b"#!/bin/sh\n");
        push_entry(&mut script, TRAILER_NAME, 0, &[]);
        assert!(matches!(
            prepare_verified_boot_archive(&script, Some(1024), crate::elf::Machine::Aarch64),
            Err(CpioError::InvalidInitElf)
        ));
    }
}
