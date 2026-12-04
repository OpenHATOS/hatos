//! Exercise the Rust reader against images written by e2fsprogs.

use std::{
    fs::{self, File},
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

use hatos_fsprobe::seal_superblock;
use kernel_core::{
    abi::{errno, file_mode},
    block::{BlockDevice, SECTOR_SIZE},
    ext4::{Error, Ext4Fs, MountOptions, ROOT_INO},
};

const BLOCK: usize = 4096;

struct Fixture {
    dir: PathBuf,
    root: PathBuf,
    image: PathBuf,
}

fn checked(mut command: Command) -> Output {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = std::env::temp_dir();
        let dir = loop {
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("hatos-ext4-{}-{seq}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => panic!("cannot create ext4 fixture: {err}"),
            }
        };
        let root = dir.join("root");
        fs::create_dir(&root).unwrap();
        let image = dir.join("fixture.img");
        Self { dir, root, image }
    }

    fn mkfs(&self, extra_features: &str) {
        let mut version = Command::new("mke2fs");
        version.arg("-V");
        let version = checked(version);
        assert!(String::from_utf8_lossy(&version.stderr).starts_with("mke2fs 1.47."));
        let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let profile = fs::read_to_string(repository.join("config/ext4-features.conf")).unwrap();
        let features = format!("none,{}{extra_features}", profile.trim());
        let mut command = Command::new("mke2fs");
        command
            .env("MKE2FS_CONFIG", repository.join("config/mke2fs.conf"))
            .args([
                "-q",
                "-F",
                "-T",
                "hatos",
                "-O",
                &features,
                "-b",
                "4096",
                "-I",
                "256",
                "-g",
                "1024",
                "-J",
                "size=4",
                "-E",
                "lazy_itable_init=0,lazy_journal_init=0,root_owner=0:0",
                "-L",
                "hatos-test",
                "-d",
            ])
            .arg(&self.root)
            .arg(&self.image)
            .arg("32768k");
        checked(command);
    }

    fn debugfs(&self, requests: &str) {
        let batch = self.dir.join("debugfs.cmd");
        fs::write(&batch, requests).unwrap();
        let mut command = Command::new("debugfs");
        command.arg("-w").arg("-f").arg(batch).arg(&self.image);
        let output = checked(command);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
    }

    fn load(&self) -> Vec<u8> {
        fs::read(&self.image).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct TestDisk<'a>(&'a [u8]);

impl BlockDevice for TestDisk<'_> {
    fn read_sector(&mut self, lba: u32, dst: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        let at = lba as usize * SECTOR_SIZE;
        dst.copy_from_slice(self.0.get(at..at + SECTOR_SIZE).ok_or(-errno::EIO)?);
        Ok(())
    }

    fn write_sector(&mut self, _: u32, _: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        panic!("a read-only mount must never write");
    }

    fn sector_count(&self) -> u64 {
        (self.0.len() / SECTOR_SIZE) as u64
    }
}

fn mount(bytes: &[u8]) -> Result<Ext4Fs<TestDisk<'_>>, Error> {
    Ext4Fs::mount(TestDisk(bytes), MountOptions::parse(true, "").unwrap())
}

fn edit_super(image: &mut [u8], edit: impl FnOnce(&mut [u8; 1024])) {
    let superblock: &mut [u8; 1024] = (&mut image[1024..2048]).try_into().unwrap();
    edit(superblock);
    seal_superblock(superblock);
}

fn field(image: &mut [u8], offset: usize, value: u32) {
    image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn mount_error(bytes: &[u8]) -> Error {
    match mount(bytes) {
        Ok(_) => panic!("corrupt or unsupported volume was mounted"),
        Err(error) => error,
    }
}

#[test]
fn mounts_the_pinned_profile_and_checks_every_group() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    {
        let fs = mount(&bytes).unwrap();
        let sb = fs.superblock();
        assert_eq!((sb.compat, sb.incompat, sb.ro_compat), (0x0c, 0x242, 0x46b));
        assert_eq!(sb.label, "hatos-test");
        assert_ne!(sb.uuid, [0; 16]);
        assert_eq!(fs.statfs().f_type, 0xef53);
        assert_eq!(fs.statfs().f_blocks, 8192);
        assert!(fs.inode_table(7).is_ok());
    }

    bytes[BLOCK + 7 * 32] ^= 1;
    assert_eq!(mount_error(&bytes), Error::Checksum("group descriptor", 7));
    bytes[BLOCK + 7 * 32] ^= 1;
    bytes[1024 + 120] ^= 1;
    assert_eq!(
        mount_error(&bytes),
        Error::Checksum("primary superblock", 0)
    );
    bytes[1024 + 120] ^= 1;
    assert_eq!(
        mount_error(&bytes[..bytes.len() - SECTOR_SIZE]).errno(),
        -errno::EUCLEAN
    );
}

#[test]
fn refuses_disallowed_features_and_pending_recovery() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let original = fixture.load();
    let mut bytes = original.clone();
    for (offset, mask, name) in [
        (0x60, 0x80u32, "64bit"),
        (0x60, 0x10, "meta_bg"),
        (0x60, 0x8000, "inline_data"),
        (0x64, 0x200, "bigalloc"),
        (0x64, 0x100, "quota"),
        (0x64, 0x10, "gdt_csum"),
        (0x5c, 0x400, "fast_commit"),
        (0x5c, 0x1000, "orphan_file"),
        (0x5c, 0x200, "sparse_super2"),
    ] {
        edit_super(&mut bytes, |sb| {
            sb[offset + mask.trailing_zeros() as usize / 8] |= 1u8 << (mask.trailing_zeros() % 8);
        });
        assert_eq!(mount_error(&bytes), Error::Unsupported(name));
        bytes[1024..2048].copy_from_slice(&original[1024..2048]);
    }
    assert!(matches!(
        Ext4Fs::mount(TestDisk(&original), MountOptions::parse(false, "").unwrap(),),
        Err(Error::ReadOnly)
    ));
    assert_eq!(MountOptions::parse(true, "cheese"), Err(Error::BadOption));

    edit_super(&mut bytes, |sb| sb[0x60] |= 4);
    assert_eq!(mount_error(&bytes), Error::NeedsRecovery);
    assert!(matches!(
        Ext4Fs::mount(
            TestDisk(&bytes),
            MountOptions::parse(true, "noload").unwrap(),
        ),
        Err(Error::NeedsRecovery)
    ));

    bytes[1024..2048].copy_from_slice(&original[1024..2048]);
    edit_super(&mut bytes, |sb| {
        field(sb, 0, 0);
    });
    assert_eq!(
        mount_error(&bytes),
        Error::Corrupt("filesystem geometry", 0)
    );
}

#[test]
fn reads_directory_file_metadata_holes_and_both_symlink_types() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.root.join("dir")).unwrap();
    let mut backing = File::create(fixture.root.join("dir/file")).unwrap();
    backing.write_all(b"hello").unwrap();
    backing.seek(SeekFrom::Start(8 * BLOCK as u64 + 7)).unwrap();
    backing.write_all(b"last").unwrap();
    let long = "x".repeat(200);
    std::os::unix::fs::symlink("dir/file", fixture.root.join("link")).unwrap();
    std::os::unix::fs::symlink(&long, fixture.root.join("long-link")).unwrap();
    fixture.mkfs("");
    fixture.debugfs("sif /dir/file uid 70000\nsif /dir/file gid 70001\n");
    let bytes = fixture.load();
    let mut fs = mount(&bytes).unwrap();
    let dir = fs.lookup(ROOT_INO, "dir").unwrap();
    let file = fs.lookup(dir, "file").unwrap();
    let stat = fs.stat(file, 11).unwrap();
    assert_eq!((stat.st_uid, stat.st_gid, stat.st_dev), (70000, 70001, 11));
    assert_eq!(stat.st_mode & file_mode::S_IFMT, file_mode::S_IFREG);
    assert_eq!(fs.parent(dir), Ok(ROOT_INO));
    let list = fs.readdir(dir).unwrap();
    assert_eq!(
        list.iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        [".", "..", "file"]
    );

    let mut output = vec![0xff; 10 * BLOCK];
    let read = fs.read(file, 0, &mut output).unwrap();
    assert_eq!(read, 8 * BLOCK + 11);
    assert_eq!(&output[..5], b"hello");
    assert_eq!(&output[8 * BLOCK + 7..read], b"last");
    assert!(output[5..8 * BLOCK + 7].iter().all(|&v| v == 0));
    assert_eq!(output[read], 0xff);
    assert_eq!(fs.read(file, u64::MAX, &mut output), Ok(0));

    let link = fs.lookup(ROOT_INO, "link").unwrap();
    let long_link = fs.lookup(ROOT_INO, "long-link").unwrap();
    assert_eq!(fs.readlink(link).unwrap(), "dir/file");
    assert_eq!(fs.readlink(long_link).unwrap(), long);
}

#[test]
fn reads_indexed_directory_and_rejects_corrupted_metadata() {
    let fixture = Fixture::new();
    let dir = fixture.root.join("indexed");
    fs::create_dir(&dir).unwrap();
    for index in 0..450usize {
        fs::write(dir.join(format!("entry-{index:03}-long-name")), []).unwrap();
    }
    fixture.mkfs(",dir_index");
    let output = Command::new("e2fsck")
        .args(["-fyD"])
        .arg(&fixture.image)
        .output()
        .unwrap();
    assert!(matches!(output.status.code(), Some(0 | 1)), "{output:?}");
    let mut bytes = fixture.load();
    let (number, inode_at) = {
        let mut fs = mount(&bytes).unwrap();
        let number = fs.lookup(ROOT_INO, "indexed").unwrap();
        assert_eq!(fs.readdir(number).unwrap().len(), 452);
        assert!(fs.lookup(number, "entry-448-long-name").is_ok());
        assert_eq!(fs.lookup(number, "missing"), Err(Error::Io(-errno::ENOENT)));
        (number, inode_offset(&fs, number))
    };
    assert_ne!(bytes[inode_at + 33] & 0x10, 0, "directory must be indexed");
    let block =
        u32::from_le_bytes(bytes[inode_at + 60..inode_at + 64].try_into().unwrap()) as usize;
    bytes[block * BLOCK + 8] ^= 1;
    assert!(matches!(
        mount(&bytes).unwrap().readdir(number),
        Err(Error::Checksum("directory index", _))
    ));
    bytes[inode_at + 8] ^= 1;
    assert_eq!(
        mount(&bytes).unwrap().stat(number, 0).unwrap_err(),
        Error::Checksum("inode", u64::from(number))
    );
}

fn inode_offset(fs: &Ext4Fs<TestDisk<'_>>, number: u32) -> usize {
    let sb = fs.superblock();
    let group = (number - 1) / sb.inodes_per_group;
    let index = (number - 1) % sb.inodes_per_group;
    usize::try_from(fs.inode_table(group).unwrap() * u64::from(sb.block_size)).unwrap()
        + index as usize * usize::from(sb.inode_size)
}

fn seal_inode(bytes: &mut [u8], at: usize, ino: u32) {
    let seed = hatos_fsprobe::crc32c_raw(u32::MAX, &bytes[1024 + 104..1024 + 120]);
    let raw = &mut bytes[at..at + 256];
    let seed = hatos_fsprobe::crc32c_raw(seed, &ino.to_le_bytes());
    let seed = hatos_fsprobe::crc32c_raw(seed, &raw[100..104]);
    raw[124..126].fill(0);
    raw[130..132].fill(0);
    let sum = hatos_fsprobe::crc32c_raw(seed, raw).to_le_bytes();
    raw[124..126].copy_from_slice(&sum[..2]);
    raw[130..132].copy_from_slice(&sum[2..]);
}

#[test]
fn reads_a_deep_extent_tree_and_rejects_a_corrupt_extent_block() {
    let fixture = Fixture::new();
    let pattern = (0..BLOCK)
        .map(|n| u8::try_from(n % 251).unwrap())
        .collect::<Vec<_>>();
    let mut file = File::create(fixture.root.join("deep")).unwrap();
    for _ in 0..360 {
        file.write_all(&pattern).unwrap();
    }
    fixture.mkfs("");
    let mut requests = String::new();
    for block in (1..360).step_by(2) {
        use std::fmt::Write as _;
        writeln!(requests, "punch /deep {block} {block}").unwrap();
    }
    fixture.debugfs(&requests);
    let mut bytes = fixture.load();
    let (number, inode_at) = {
        let mut fs = mount(&bytes).unwrap();
        let number = fs.lookup(ROOT_INO, "deep").unwrap();
        let inode_at = inode_offset(&fs, number);
        assert_ne!(bytes[inode_at + 46], 0);
        let mut actual = [0; BLOCK];
        for block in [0, 1, 90, 91, 350, 359] {
            assert_eq!(
                fs.read(number, block * BLOCK as u64, &mut actual),
                Ok(BLOCK)
            );
            if block % 2 == 0 {
                assert_eq!(actual.as_slice(), pattern);
            } else {
                assert_eq!(actual, [0; BLOCK]);
            }
        }
        (number, inode_at)
    };
    let physical =
        u32::from_le_bytes(bytes[inode_at + 56..inode_at + 60].try_into().unwrap()) as usize;
    bytes[physical * BLOCK + BLOCK - 1] ^= 1;
    assert_eq!(
        mount(&bytes).unwrap().read(number, 0, &mut [0; 16]),
        Err(Error::Checksum("extent block", physical as u64))
    );
}

#[test]
fn reads_the_legacy_direct_and_indirect_block_map() {
    let fixture = Fixture::new();
    fs::write(fixture.root.join("legacy"), [0x5b; 2 * BLOCK]).unwrap();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let (number, at) = {
        let mut fs = mount(&bytes).unwrap();
        let number = fs.lookup(ROOT_INO, "legacy").unwrap();
        (number, inode_offset(&fs, number))
    };
    let data_block = u32::from_le_bytes(bytes[at + 60..at + 64].try_into().unwrap());
    field(&mut bytes, at + 32, 0);
    bytes[at + 40..at + 100].fill(0);
    field(&mut bytes, at + 40, data_block);
    field(&mut bytes, at + 40 + 12 * 4, data_block + 1);
    field(&mut bytes, (data_block + 1) as usize * BLOCK, data_block);
    field(&mut bytes, at + 4, 13 * u32::try_from(BLOCK).unwrap());
    seal_inode(&mut bytes, at, number);
    let mut fs = mount(&bytes).unwrap();
    let mut read = [0; 24];
    assert_eq!(fs.read(number, 0, &mut read), Ok(read.len()));
    assert_eq!(read, [0x5b; 24]);
    assert_eq!(fs.read(number, BLOCK as u64, &mut read), Ok(read.len()));
    assert_eq!(read, [0; 24]);
    assert_eq!(
        fs.read(number, 12 * BLOCK as u64, &mut read),
        Ok(read.len())
    );
    assert_eq!(read, [0x5b; 24]);
}

#[test]
fn rejects_a_directory_with_duplicate_physical_blocks() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let at = inode_offset(&mount(&bytes).unwrap(), ROOT_INO);
    let block = u32::from_le_bytes(bytes[at + 60..at + 64].try_into().unwrap());
    field(&mut bytes, at + 32, 0);
    bytes[at + 40..at + 100].fill(0);
    field(&mut bytes, at + 40, block);
    field(&mut bytes, at + 44, block);
    field(&mut bytes, at + 4, u32::try_from(2 * BLOCK).unwrap());
    field(
        &mut bytes,
        at + 28,
        u32::try_from(2 * BLOCK / SECTOR_SIZE).unwrap(),
    );
    seal_inode(&mut bytes, at, ROOT_INO);
    let mut fs = mount(&bytes).unwrap();
    assert_eq!(
        fs.readdir(ROOT_INO).unwrap_err(),
        Error::Corrupt("duplicate directory block", u64::from(block))
    );
}

#[test]
fn validates_descriptor_geometry_even_with_a_valid_checksum() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let seed = hatos_fsprobe::crc32c_raw(u32::MAX, &bytes[1024 + 104..1024 + 120]);
    let desc = &mut bytes[BLOCK..BLOCK + 32];
    field(desc, 8, 8192);
    desc[30..].fill(0);
    let sum = hatos_fsprobe::crc32c_raw(hatos_fsprobe::crc32c_raw(seed, &[0; 4]), desc);
    desc[30..].copy_from_slice(&sum.to_le_bytes()[..2]);
    assert_eq!(mount_error(&bytes), Error::Corrupt("group descriptor", 0));
}

#[test]
fn reads_uninitialized_extents_as_zero_without_reading_their_data() {
    let fixture = Fixture::new();
    File::create(fixture.root.join("unwritten"))
        .unwrap()
        .set_len(12 * BLOCK as u64)
        .unwrap();
    fixture.mkfs("");
    fixture.debugfs("fallocate /unwritten 8 9\n");
    let mut bytes = fixture.load();
    let (number, data_at) = {
        let mut fs = mount(&bytes).unwrap();
        let number = fs.lookup(ROOT_INO, "unwritten").unwrap();
        assert!(fs.stat(number, 0).unwrap().st_blocks > 0);
        let at = inode_offset(&fs, number);
        let encoded_len = u16::from_le_bytes(bytes[at + 56..at + 58].try_into().unwrap());
        assert_eq!(encoded_len, 0x8002);
        let block = u32::from_le_bytes(bytes[at + 60..at + 64].try_into().unwrap());
        (number, block as usize * BLOCK)
    };
    bytes[data_at..data_at + BLOCK].fill(0x6b);
    let mut fs = mount(&bytes).unwrap();
    let mut output = [0xff; BLOCK];
    assert_eq!(fs.read(number, 8 * BLOCK as u64, &mut output), Ok(BLOCK));
    assert_eq!(output, [0; BLOCK]);
}
