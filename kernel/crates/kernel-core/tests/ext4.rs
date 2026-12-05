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

    fn read_only(&self) -> bool {
        true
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
fn refuses_disallowed_features_and_checks_recovery_options() {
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
        assert!(matches!(
            Ext4Fs::mount(TestDisk(&bytes), MountOptions::parse(false, "").unwrap()),
            Err(Error::Unsupported(reason)) if reason == name
        ));
        bytes[1024..2048].copy_from_slice(&original[1024..2048]);
    }
    assert!(matches!(
        Ext4Fs::mount(TestDisk(&original), MountOptions::parse(false, "").unwrap(),),
        Err(Error::ReadOnly)
    ));
    assert_eq!(MountOptions::parse(true, "cheese"), Err(Error::BadOption));

    edit_super(&mut bytes, |sb| sb[0x60] |= 4);
    assert_eq!(mount_error(&bytes), Error::ReplayRequiresWrites);
    assert!(
        Ext4Fs::mount(
            TestDisk(&bytes),
            MountOptions::parse(true, "noload").unwrap()
        )
        .is_ok()
    );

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

struct JournalDisk<'a> {
    bytes: &'a mut [u8],
    flushes: usize,
    writes: usize,
}

impl BlockDevice for JournalDisk<'_> {
    fn read_sector(&mut self, lba: u32, dst: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        TestDisk(self.bytes).read_sector(lba, dst)
    }

    fn write_sector(&mut self, lba: u32, src: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        let at = lba as usize * SECTOR_SIZE;
        self.bytes
            .get_mut(at..at + SECTOR_SIZE)
            .ok_or(-errno::EIO)?
            .copy_from_slice(src);
        self.writes += 1;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), i64> {
        self.flushes += 1;
        Ok(())
    }

    fn sector_count(&self) -> u64 {
        TestDisk(self.bytes).sector_count()
    }
}

fn image_blocks(fixture: &Fixture, path: &str) -> Vec<usize> {
    let mut command = Command::new("debugfs");
    command
        .arg("-R")
        .arg(format!("blocks {path}"))
        .arg(&fixture.image);
    String::from_utf8(checked(command).stdout)
        .unwrap()
        .split_whitespace()
        .map(|block| block.parse().unwrap())
        .collect()
}

#[test]
fn read_only_mount_replays_plain_and_v3_journals_written_by_debugfs() {
    for checksum_option in ["", " -c"] {
        let fixture = Fixture::new();
        let original = [0x61; BLOCK];
        let mut wanted = [0x73; BLOCK];
        wanted[..4].copy_from_slice(&0xc03b_3998u32.to_be_bytes());
        fs::write(fixture.root.join("home"), original).unwrap();
        fixture.mkfs("");
        let home = image_blocks(&fixture, "/home")[0];
        let image_data = fixture.dir.join("replacement");
        fs::write(&image_data, wanted).unwrap();
        fixture.debugfs(&format!(
            "jo{checksum_option}\njw -b {home} {}\njc\n",
            image_data.display()
        ));
        let journal = image_blocks(&fixture, "<8>")[0];

        let mut bytes = fixture.load();
        assert_eq!(&bytes[home * BLOCK..(home + 1) * BLOCK], &original);
        let mut disk = JournalDisk {
            bytes: &mut bytes,
            flushes: 0,
            writes: 0,
        };
        let fs = Ext4Fs::mount(&mut disk, MountOptions::parse(true, "").unwrap())
            .ok()
            .unwrap();
        assert_eq!(fs.superblock().incompat & 4, 0);
        assert_eq!(disk.writes, BLOCK / SECTOR_SIZE + 3);
        assert_eq!(disk.flushes, 3);
        assert_eq!(&bytes[home * BLOCK..(home + 1) * BLOCK], &wanted);
        assert_eq!(&bytes[journal * BLOCK + 28..journal * BLOCK + 32], &[0; 4]);
        assert!(mount(&bytes).is_ok());
        fs::write(&fixture.image, bytes).unwrap();
        let mut fsck = Command::new("e2fsck");
        fsck.arg("-fn").arg(&fixture.image);
        checked(fsck);
    }
}

#[test]
fn corrupt_logged_data_replays_other_blocks_without_retiring_journal() {
    let fixture = Fixture::new();
    let original = [0x61; BLOCK * 2];
    let wanted = [0x73; BLOCK * 2];
    fs::write(fixture.root.join("home"), original).unwrap();
    fixture.mkfs("");
    let homes = image_blocks(&fixture, "/home");
    let image_data = fixture.dir.join("replacement");
    fs::write(&image_data, wanted).unwrap();
    fixture.debugfs(&format!(
        "jo -c\njw -b {},{} {}\njc\n",
        homes[0],
        homes[1],
        image_data.display()
    ));
    let journal = image_blocks(&fixture, "<8>");

    let mut bytes = fixture.load();
    bytes[journal[2] * BLOCK + 512] ^= 1;
    let mut disk = JournalDisk {
        bytes: &mut bytes,
        flushes: 0,
        writes: 0,
    };
    let error = match Ext4Fs::mount(&mut disk, MountOptions::parse(true, "").unwrap()) {
        Ok(_) => panic!("bad data checksum was accepted"),
        Err(Error::Journal(error)) => error,
        Err(error) => panic!("{error:?}"),
    };
    assert_eq!(error.errno, -errno::EBADMSG);
    assert!(error.replayed_before_failure);
    assert_eq!(disk.writes, BLOCK / SECTOR_SIZE);
    assert_eq!(disk.flushes, 1);
    assert_eq!(
        &bytes[homes[0] * BLOCK..(homes[0] + 1) * BLOCK],
        &original[..BLOCK]
    );
    assert_eq!(
        &bytes[homes[1] * BLOCK..(homes[1] + 1) * BLOCK],
        &wanted[..BLOCK]
    );
    assert_ne!(bytes[1024 + 0x60] & 4, 0);
    assert_eq!(
        &bytes[journal[0] * BLOCK + 28..journal[0] * BLOCK + 32],
        &[0, 0, 0, 1]
    );
}

#[test]
fn a_later_revoke_suppresses_replay_only_if_its_commit_is_durable() {
    let fixture = Fixture::new();
    let original = [0x61; BLOCK];
    let wanted = [0x73; BLOCK];
    fs::write(fixture.root.join("home"), original).unwrap();
    fixture.mkfs("");
    let home = image_blocks(&fixture, "/home")[0];
    let image_data = fixture.dir.join("replacement");
    fs::write(&image_data, wanted).unwrap();
    fixture.debugfs(&format!(
        "jo -c\njw -b {home} {}\njw -r {home}\njc\n",
        image_data.display()
    ));
    let journal = image_blocks(&fixture, "<8>");
    let image = fixture.load();

    for (torn_sector, expected) in [(None, original), (Some(0), wanted), (Some(1), original)] {
        let mut bytes = image.clone();
        if let Some(index) = torn_sector {
            // The second commit follows the revoke, at logical journal block 5.
            let torn = journal[5] * BLOCK + index * SECTOR_SIZE;
            bytes[torn..torn + SECTOR_SIZE].fill(0xa5);
        }
        let mut disk = JournalDisk {
            bytes: &mut bytes,
            flushes: 0,
            writes: 0,
        };
        if let Err(err) = Ext4Fs::mount(&mut disk, MountOptions::parse(true, "").unwrap()) {
            panic!("journal cut at {torn_sector:?} failed: {err}");
        }
        assert_eq!(&bytes[home * BLOCK..(home + 1) * BLOCK], &expected);
        assert_eq!(
            &bytes[journal[0] * BLOCK + 28..journal[0] * BLOCK + 32],
            &[0; 4]
        );
    }
}

#[test]
fn checksummed_descriptor_corruption_in_a_committed_transaction_writes_nothing() {
    let fixture = Fixture::new();
    fs::write(fixture.root.join("home"), [0x61; BLOCK]).unwrap();
    fixture.mkfs("");
    let home = image_blocks(&fixture, "/home")[0];
    let image_data = fixture.dir.join("replacement");
    fs::write(&image_data, [0x73; BLOCK]).unwrap();
    fixture.debugfs(&format!(
        "jo -c\njw -b {home} {}\njc\n",
        image_data.display()
    ));
    let journal = image_blocks(&fixture, "<8>");
    let mut bytes = fixture.load();
    bytes[(journal[1] + 1) * BLOCK - 1] ^= 1;
    let mut disk = JournalDisk {
        bytes: &mut bytes,
        flushes: 0,
        writes: 0,
    };
    assert!(matches!(
        Ext4Fs::mount(&mut disk, MountOptions::parse(true, "").unwrap()),
        Err(Error::Journal(error)) if error.errno == -errno::EBADMSG && !error.replayed_before_failure
    ));
    assert_eq!(disk.writes, 0);
    assert_eq!(disk.flushes, 1);
}

#[test]
fn journal_ring_and_transaction_ids_wrap_independently() {
    let fixture = Fixture::new();
    let original = [0x61; BLOCK];
    let wanted = [0x73; BLOCK];
    let final_data = [0x78; BLOCK];
    fs::write(fixture.root.join("home"), original).unwrap();
    fixture.mkfs("");
    let home = image_blocks(&fixture, "/home")[0];
    let first = fixture.dir.join("first");
    let second = fixture.dir.join("second");
    fs::write(&first, wanted).unwrap();
    fs::write(&second, final_data).unwrap();
    fixture.debugfs(&format!(
        "jo\njw -b {home} {}\njw -b {home} {}\njc\n",
        first.display(),
        second.display()
    ));
    let journal = image_blocks(&fixture, "<8>");
    let original_image = fixture.load();
    let size = journal.len();
    let start = u32::try_from(size - 2).unwrap();
    let super_at = journal[0] * BLOCK;
    let mut bytes = original_image.clone();
    bytes[super_at + 24..super_at + 28].copy_from_slice(&u32::MAX.to_be_bytes());
    bytes[super_at + 28..super_at + 32].copy_from_slice(&start.to_be_bytes());
    for (index, log_block) in [size - 2, size - 1, 1, 2, 3, 4].into_iter().enumerate() {
        let source = journal[index + 1] * BLOCK;
        let dest = journal[log_block] * BLOCK;
        bytes[dest..dest + BLOCK].copy_from_slice(&original_image[source..source + BLOCK]);
        if index % 3 != 1 {
            let sequence = if index < 3 { u32::MAX } else { 0 };
            bytes[dest + 8..dest + 12].copy_from_slice(&sequence.to_be_bytes());
        }
    }

    let mut no_commit = bytes.clone();
    no_commit[journal[1] * BLOCK] = 0;
    for (mut image, next_head, expected) in [(bytes, 5, final_data), (no_commit, start, original)] {
        let mut disk = JournalDisk {
            bytes: &mut image,
            flushes: 0,
            writes: 0,
        };
        if let Err(err) = Ext4Fs::mount(&mut disk, MountOptions::parse(true, "").unwrap()) {
            panic!("journal wrap failed: {err}");
        }
        assert_eq!(&image[home * BLOCK..(home + 1) * BLOCK], &expected);
        assert_eq!(
            &image[super_at + 88..super_at + 92],
            &next_head.to_be_bytes()
        );
    }
}

#[path = "ext4/journal_write.rs"]
mod journal_write;

#[test]
fn refuses_unsupported_tags_in_a_committed_descriptor_before_replay() {
    let fixture = Fixture::new();
    fs::write(fixture.root.join("home"), [0x61; BLOCK]).unwrap();
    fixture.mkfs("");
    let home = image_blocks(&fixture, "/home")[0];
    let data = fixture.dir.join("replacement");
    fs::write(&data, [0x72; BLOCK]).unwrap();
    fixture.debugfs(&format!("jo -c\njw -b {home} {}\njc\n", data.display()));
    let journal = image_blocks(&fixture, "<8>");
    let original = fixture.load();
    let seed = hatos_fsprobe::crc32c_raw(
        u32::MAX,
        &original[journal[0] * BLOCK + 48..journal[0] * BLOCK + 64],
    );
    for (offset, bit) in [(19, 4), (23, 1)] {
        let mut bytes = original.clone();
        let descriptor = &mut bytes[journal[1] * BLOCK..(journal[1] + 1) * BLOCK];
        descriptor[offset] |= bit;
        descriptor[BLOCK - 4..].fill(0);
        let checksum = hatos_fsprobe::crc32c_raw(seed, descriptor);
        descriptor[BLOCK - 4..].copy_from_slice(&checksum.to_be_bytes());
        let mut disk = JournalDisk {
            bytes: &mut bytes,
            flushes: 0,
            writes: 0,
        };
        assert!(matches!(
            Ext4Fs::mount(&mut disk, MountOptions::parse(true, "").unwrap()),
            Err(Error::Journal(error)) if error.errno == -errno::EUCLEAN && !error.replayed_before_failure
        ));
        assert_eq!(disk.writes, 0);
    }
}

#[test]
fn checks_the_uuid_before_replaying_the_internal_log() {
    let fixture = Fixture::new();
    fs::write(fixture.root.join("home"), [0x61; BLOCK]).unwrap();
    fixture.mkfs("");
    let home = image_blocks(&fixture, "/home")[0];
    let data = fixture.dir.join("replacement");
    fs::write(&data, [0x72; BLOCK]).unwrap();
    // A plain journal has no checksum fields to change when substituting its UUID.
    fixture.debugfs(&format!("jo\njw -b {home} {}\njc\n", data.display()));
    let mut bytes = fixture.load();
    let at = image_blocks(&fixture, "<8>")[0] * BLOCK;
    bytes[at + 48] ^= 1;
    let mut disk = JournalDisk {
        bytes: &mut bytes,
        flushes: 0,
        writes: 0,
    };
    assert!(matches!(
        Ext4Fs::mount(&mut disk, MountOptions::parse(true, "").unwrap()),
        Err(Error::Corrupt("internal journal UUID", 8))
    ));
    assert_eq!(disk.writes, 0);
}

#[test]
fn journal_can_update_the_primary_superblock_without_touching_the_reserved_prefix() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let original = fixture.load();
    let data = fixture.dir.join("replacement");
    for (change_reserved, clear_recovery, change_cluster) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        fs::write(&fixture.image, &original).unwrap();
        let mut primary = original[..BLOCK].to_vec();
        // Change a field that ext4's journal is allowed to update.
        edit_super(&mut primary, |superblock| {
            superblock[0x30..0x34].copy_from_slice(&100u32.to_le_bytes());
            if !clear_recovery {
                superblock[0x60] |= 4;
            }
            if change_cluster {
                superblock[0x24] ^= 1;
            }
        });
        if change_reserved {
            primary[512] = 0x10;
        }
        fs::write(&data, primary).unwrap();
        fixture.debugfs(&format!("jo -c\njw -b 0 {}\njc\n", data.display()));
        let mut bytes = fixture.load();
        let mut disk = JournalDisk {
            bytes: &mut bytes,
            flushes: 0,
            writes: 0,
        };
        let result = Ext4Fs::mount(&mut disk, MountOptions::parse(true, "").unwrap());
        if change_reserved || clear_recovery || change_cluster {
            assert!(matches!(result, Err(Error::Journal(err)) if err.errno == -errno::EUCLEAN));
            assert_eq!(disk.writes, 0);
        } else {
            assert!(result.is_ok());
            assert_eq!(&disk.bytes[1024 + 0x30..1024 + 0x34], &100u32.to_le_bytes());
            assert_eq!(disk.writes, 5);
        }
    }
}

#[path = "ext4/mutation.rs"]
mod mutation;

#[path = "ext4/reclaim.rs"]
mod reclaim;
