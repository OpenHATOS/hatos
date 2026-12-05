use super::*;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A fixture file under `build/fsprobe-tests`, created exclusively (a stale
/// name is an error, never reused) and removed when dropped, so a failing
/// test leaves nothing behind.
struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl std::ops::Deref for Fixture {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Fixture {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<std::ffi::OsStr> for Fixture {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

fn fixture_path() -> Fixture {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../build/fsprobe-tests");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!(
        "{}-{}.img",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap_or_else(|e| panic!("fixture {} must be new: {e}", path.display()));
    Fixture(path)
}

fn ext4_fixture() -> Fixture {
    let path = fixture_path();
    File::create(&path)
        .unwrap()
        .set_len(16 * 1024 * 1024)
        .unwrap();
    let status = Command::new("mke2fs")
        .args([
            "-q",
            "-F",
            "-t",
            "ext4",
            "-O",
            "metadata_csum",
            "-b",
            "4096",
            "-J",
            "size=4",
            "-L",
            "hatos-test",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

fn superblock(path: &Path) -> [u8; 1024] {
    let mut f = File::open(path).unwrap();
    f.seek(SeekFrom::Start(1024)).unwrap();
    let mut bytes = [0; 1024];
    f.read_exact(&mut bytes).unwrap();
    bytes
}

mod positive {
    use super::*;

    #[test]
    fn crc32c_known_vectors() {
        assert_eq!(crc32c(0, b"123456789"), 0xe306_9283);
        assert_eq!(crc32c(0, b""), 0);
        // Continuing from a previous result equals one pass.
        let first = crc32c(0, b"1234");
        assert_eq!(crc32c(first, b"56789"), 0xe306_9283);
        // Linux's raw form with the usual ~0 seed is the complement.
        assert_eq!(crc32c_raw(!0, b"123456789"), !0xe306_9283);
    }

    #[test]
    fn ext4_probe_reads_label_state_geometry_and_masks() {
        let path = ext4_fixture();
        let sb = Ext4Super::parse(&superblock(&path)).unwrap();
        assert_eq!(sb.label, "hatos-test");
        assert_eq!(sb.block_size, 4096);
        assert_eq!(sb.blocks, 4096);
        assert_ne!(sb.state & 1, 0);
        assert_ne!(sb.compat & 4, 0, "has_journal");
        assert_ne!(sb.incompat & 0x40, 0, "extents");
        assert_ne!(sb.ro_compat & 0x400, 0, "metadata_csum");
        assert_eq!(sb.journal_inum, 8);
        assert_eq!(sb.inode_size, 256);
        assert!(sb.desc_size == 32 || sb.desc_size == 64);
        assert!(sb.checksum_ok);
        assert_ne!(sb.uuid, [0; 16]);
    }

    #[test]
    fn ext4_journal_incompat_is_read() {
        let path = ext4_fixture();
        let sb = Ext4Super::parse(&superblock(&path)).unwrap();
        let mut file = File::open(&path).unwrap();
        assert_eq!(ext4_journal_incompat(&mut file, &sb).unwrap(), 0);
        let jsb = ext4_journal_super(&mut file, &sb).unwrap();
        assert_eq!(
            (jsb.compat, jsb.incompat, jsb.start),
            (0, 0, 0),
            "a fresh journal is empty"
        );
    }

    #[test]
    fn ext4_journal_incompat_checks_csum_v3_checksum() {
        let path = ext4_fixture();
        let sb = Ext4Super::parse(&superblock(&path)).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        // The journal's first extent: find its start the same way the probe does.
        let table = le32(&bytes, 4096 + 8) as usize * 4096 + 7 * 256;
        let iblock = &bytes[table + 0x28..table + 0x28 + 60];
        let start = le32(iblock, 20) as usize * 4096;
        let jsb: &mut [u8; 1024] = (&mut bytes[start..start + 1024]).try_into().unwrap();
        jsb[0x28..0x2c].copy_from_slice(&0x10_u32.to_be_bytes());
        jsb[0x1c..0x20].copy_from_slice(&5_u32.to_be_bytes());
        seal_journal_superblock(jsb);
        assert_eq!(ext4_journal_incompat(&mut bytes, &sb).unwrap(), 0x10);
        assert_eq!(ext4_journal_super(&mut bytes, &sb).unwrap().start, 5);
        // s_feature_compat (0x24) is read too: bit 0x1 is the v1 `checksum`.
        bytes[start + 0x24..start + 0x28].copy_from_slice(&1_u32.to_be_bytes());
        let jsb: &mut [u8; 1024] = (&mut bytes[start..start + 1024]).try_into().unwrap();
        seal_journal_superblock(jsb);
        assert_eq!(ext4_journal_super(&mut bytes, &sb).unwrap().compat, 1);
        bytes[start + 0x20] ^= 1;
        assert!(matches!(
            ext4_journal_incompat(&mut bytes, &sb),
            Err(ProbeError::Checksum(_))
        ));
    }

    #[test]
    fn fat32_and_swap_labels_are_read() {
        let fat = fixture_path();
        File::create(&fat)
            .unwrap()
            .set_len(64 * 1024 * 1024)
            .unwrap();
        let status = Command::new("mkfs.fat")
            .args(["-F", "32", "-n", "HATOS-BOOT"])
            .arg(&fat)
            .output()
            .unwrap()
            .status;
        assert!(status.success());
        let mut sector = [0_u8; 512];
        File::open(&fat).unwrap().read_exact(&mut sector).unwrap();
        assert_eq!(fat_label(&sector).unwrap(), "HATOS-BOOT");

        let swap = fixture_path();
        File::create(&swap).unwrap().set_len(1024 * 1024).unwrap();
        let status = Command::new("mkswap")
            .args(["-L", "hatos-swap"])
            .arg(&swap)
            .output()
            .unwrap()
            .status;
        assert!(status.success());
        let mut page = [0_u8; 4096];
        File::open(&swap).unwrap().read_exact(&mut page).unwrap();
        assert_eq!(swap_label(&page).unwrap(), "hatos-swap");
        let header = SwapHeader::parse(&page).unwrap();
        assert_eq!(header.last_page, 255);
        assert_eq!(header.length_bytes(), 1024 * 1024);
        assert_eq!(header.bad_pages().count(), 0);
    }

    #[test]
    fn seal_superblock_makes_an_edited_superblock_valid() {
        let path = ext4_fixture();
        let mut bytes = superblock(&path);
        bytes[0x3a] |= 2;
        assert!(!Ext4Super::parse(&bytes).unwrap().checksum_ok);
        seal_superblock(&mut bytes);
        let sb = Ext4Super::parse(&bytes).unwrap();
        assert!(sb.checksum_ok);
        assert_eq!(sb.state & 2, 2);
    }

    #[test]
    fn read_at_slices_and_files_agree() {
        let data: Vec<u8> = (0..=255).collect();
        let mut a = [0_u8; 4];
        let mut v = data.clone();
        v.read_exact_at_offset(&mut a, 10).unwrap();
        assert_eq!(a, [10, 11, 12, 13]);
        let path = fixture_path();
        let mut f = OpenOptions::new()
            .write(true)
            .read(true)
            .open(&path)
            .unwrap();
        f.write_all(&data).unwrap();
        let mut b = [0_u8; 4];
        (&f).read_exact_at_offset(&mut b, 10).unwrap();
        f.read_exact_at_offset(&mut b, 10).unwrap();
        assert_eq!(a, b);
    }
}

mod negative {
    use super::*;

    #[test]
    fn ext4_probe_rejects_a_bad_checksum() {
        let path = ext4_fixture();
        let mut bytes = superblock(&path);
        bytes[0x30] ^= 1;
        assert!(!Ext4Super::parse(&bytes).unwrap().checksum_ok);
    }

    #[test]
    fn ext4_probe_rejects_a_torn_superblock_from_an_older_copy() {
        let path = ext4_fixture();
        let old = superblock(&path);
        let status = Command::new("tune2fs")
            .args(["-L", "renamed"])
            .arg(&path)
            .output()
            .unwrap()
            .status;
        assert!(status.success());
        let new = superblock(&path);
        assert_ne!(old[0x78..0x88], new[0x78..0x88]);
        assert!(Ext4Super::parse(&new).unwrap().checksum_ok);
        // Sector 2 (bytes 0..512) from the new write, sector 3 from the older copy.
        let mut torn = new;
        torn[512..].copy_from_slice(&old[512..]);
        let sb = Ext4Super::parse(&torn).unwrap();
        assert_eq!(sb.label, "renamed");
        assert!(!sb.checksum_ok);
    }

    #[test]
    fn ext4_probe_rejects_a_wrong_magic_and_block_size() {
        let mut bytes = [0_u8; 1024];
        assert!(matches!(
            Ext4Super::parse(&bytes),
            Err(ProbeError::BadSignature(_))
        ));
        bytes[0x38] = 0x53;
        bytes[0x39] = 0xef;
        bytes[0x18] = 7;
        assert!(matches!(
            Ext4Super::parse(&bytes),
            Err(ProbeError::Corrupt(_))
        ));
    }

    #[test]
    fn journal_probe_names_the_failed_check() {
        let path = ext4_fixture();
        let sb = Ext4Super::parse(&superblock(&path)).unwrap();
        let mut external = sb.clone();
        external.journal_inum = 0;
        let mut bytes = fs::read(&path).unwrap();
        assert!(matches!(
            ext4_journal_incompat(&mut bytes, &external),
            Err(ProbeError::Unsupported(_))
        ));
        let mut geometry = sb.clone();
        geometry.inodes_per_group = 0;
        assert!(matches!(
            ext4_journal_incompat(&mut bytes, &geometry),
            Err(ProbeError::Corrupt(_))
        ));
        // A device too short to hold the group descriptor table is an I/O error.
        let mut short = vec![0_u8; 1024];
        assert!(matches!(
            ext4_journal_incompat(&mut short, &sb),
            Err(ProbeError::Io(_))
        ));
        // A zeroed inode table is not an extent tree.
        let table = le32(&bytes, 4096 + 8) as usize * 4096 + 7 * 256;
        bytes[table + 0x28..table + 0x28 + 60].fill(0);
        let message = ext4_journal_incompat(&mut bytes, &sb)
            .unwrap_err()
            .to_string();
        assert!(message.contains("extents"), "{message}");
    }

    #[test]
    fn fat_and_swap_probes_reject_foreign_sectors() {
        assert!(fat_label(&[0; 512]).is_err());
        let mut sector = [0_u8; 512];
        sector[510] = 0x55;
        sector[511] = 0xaa;
        assert!(
            fat_label(&sector)
                .unwrap_err()
                .to_string()
                .contains("FAT32")
        );
        assert!(swap_label(&[0; 4096]).is_err());
        let mut page = [0_u8; 4096];
        page[4086..].copy_from_slice(b"SWAPSPACE2");
        assert!(
            swap_label(&page)
                .unwrap_err()
                .to_string()
                .contains("version")
        );
    }

    #[test]
    fn swap_header_bounds_its_bad_page_table_and_page_numbers() {
        let mut page = [0; 4096];
        page[4086..].copy_from_slice(b"SWAPSPACE2");
        page[1024..1028].copy_from_slice(&1_u32.to_le_bytes());
        assert!(SwapHeader::parse(&page).is_err());
        page[1028..1032].copy_from_slice(&255_u32.to_le_bytes());
        page[1036..1052].fill(42);

        for count in [638_u32, u32::MAX] {
            page[1032..1036].copy_from_slice(&count.to_le_bytes());
            assert!(SwapHeader::parse(&page).is_err());
        }
        page[1032..1036].copy_from_slice(&1_u32.to_le_bytes());
        for index in [0_u32, 256] {
            page[1536..1540].copy_from_slice(&index.to_le_bytes());
            assert!(SwapHeader::parse(&page).is_err());
        }
        page[1536..1540].copy_from_slice(&254_u32.to_le_bytes());
        let header = SwapHeader::parse(&page).unwrap();
        assert_eq!(header.uuid, [42; 16]);
        assert_eq!(header.bad_pages().collect::<Vec<_>>(), [254]);
    }

    #[test]
    fn probe_error_displays_each_variant() {
        let io = ProbeError::from(std::io::Error::other("boom"));
        assert!(io.to_string().contains("boom"));
        for e in [
            ProbeError::BadSignature("a"),
            ProbeError::Checksum("b"),
            ProbeError::Corrupt("c"),
            ProbeError::Unsupported("d"),
        ] {
            assert_eq!(e.to_string().len(), 1);
        }
    }
}

mod robustness {
    use super::*;

    #[test]
    fn short_reads_are_errors_not_panics() {
        let mut data: &[u8] = &[1, 2, 3];
        let mut buf = [0_u8; 8];
        assert!(data.read_exact_at_offset(&mut buf, 0).is_err());
        assert!(data.read_exact_at_offset(&mut buf, u64::MAX).is_err());
    }

    #[test]
    fn random_superblocks_never_panic() {
        let mut seed = 0x1234_5678_u32;
        for _ in 0..200 {
            let mut sb = [0_u8; 1024];
            for b in &mut sb {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *b = (seed >> 24) as u8;
            }
            sb[0x38] = 0x53;
            sb[0x39] = 0xef;
            sb[0x18] &= 3;
            if let Ok(parsed) = Ext4Super::parse(&sb) {
                let mut dev = vec![0_u8; 8192];
                let _ = ext4_journal_incompat(&mut dev, &parsed);
            }
        }
    }
}

#[test]
fn fixtures_are_exclusive_and_removed_on_drop() {
    let fixture = fixture_path();
    let path = fixture.to_path_buf();
    assert!(path.exists());
    assert!(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .is_err()
    );
    drop(fixture);
    assert!(!path.exists());
}
