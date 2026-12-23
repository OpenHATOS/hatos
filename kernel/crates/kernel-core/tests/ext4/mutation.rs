use std::{fs, process::Command};

use kernel_core::ext4::{Ext4Fs, MountOptions, WriteTime};

use super::{BLOCK, Error, Fixture, JournalDisk, ROOT_INO, checked, errno, mount};

pub(super) const TIME: WriteTime = WriteTime {
    monotonic_ns: 0,
    unix_seconds: 2_400_000_000,
};

pub(super) fn disk(bytes: &mut [u8]) -> JournalDisk<'_> {
    JournalDisk {
        bytes,
        flushes: 0,
        writes: 0,
    }
}

pub(super) fn writable(bytes: &mut [u8]) -> Ext4Fs<JournalDisk<'_>> {
    Ext4Fs::mount(disk(bytes), MountOptions::parse(false, "").unwrap())
        .unwrap_or_else(|error| panic!("{error}"))
}

pub(super) fn fsck(fixture: &Fixture, bytes: &[u8]) {
    fs::write(&fixture.image, bytes).unwrap();
    let mut command = Command::new("e2fsck");
    command.arg("-fn").arg(&fixture.image);
    checked(command);
}

#[test]
fn creates_writes_and_recovers_through_a_writable_mount() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    {
        let mut fs = writable(&mut bytes);
        let initial = fs.statfs();
        let dir = fs
            .mkdir(ROOT_INO, "persist", 0o750, (70000, 70001), TIME)
            .unwrap();
        let ino = fs.create(dir, "file", 0o640, (70000, 70001), TIME).unwrap();
        assert_eq!(fs.lookup(dir, "file"), Ok(ino));
        assert_eq!(
            fs.create(dir, "file", 0o640, (0, 0), TIME),
            Err(Error::Io(-errno::EEXIST))
        );
        assert_eq!(fs.statfs().f_ffree, initial.f_ffree - 2);
        assert_eq!(fs.parent(dir), Ok(ROOT_INO));
        let first = vec![0x42; BLOCK + 10];
        assert_eq!(fs.write(ino, 0, &first, TIME), Ok(first.len()));
        assert_eq!(fs.write(ino, (3 * BLOCK + 20) as u64, b"last", TIME), Ok(4));
        assert_eq!(fs.write(ino, 13, b"patch", TIME), Ok(5));
        let mut read = vec![0; 3 * BLOCK + 24];
        assert_eq!(fs.read(ino, 0, &mut read), Ok(read.len()));
        assert_eq!(&read[13..18], b"patch");
        assert!(
            read[BLOCK + 10..3 * BLOCK + 20]
                .iter()
                .all(|byte| *byte == 0)
        );
        assert_eq!(&read[3 * BLOCK + 20..], b"last");
        fs.set_mode(ino, 0o6600, TIME).unwrap();
        fs.set_owner(ino, 1001, 80001, TIME).unwrap();
        assert_eq!(
            fs.stat(ino, 0).unwrap().st_mtime,
            i64::try_from(TIME.unix_seconds).unwrap()
        );
        fs.sync(TIME.unix_seconds).unwrap();
        // Dropping the mount models a stop after the durable sync.
    }
    assert_ne!(bytes[1024 + 0x60] & 4, 0);
    assert_eq!(bytes[1024 + 0x3a] & 1, 1);
    let mut fs = writable(&mut bytes);
    let dir = fs.lookup(ROOT_INO, "persist").unwrap();
    let file = fs.lookup(dir, "file").unwrap();
    let stat = fs.stat(file, 0).unwrap();
    assert_eq!(
        (stat.st_uid, stat.st_gid, stat.st_mode & 0o7777),
        (1001, 80001, 0o600)
    );
    let mut last = [0u8; 4];
    assert_eq!(fs.read(file, (3 * BLOCK + 20) as u64, &mut last), Ok(4));
    assert_eq!(&last, b"last");
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    assert_eq!(bytes[1024 + 0x60] & 4, 0);
    fsck(&fixture, &bytes);
}

#[test]
fn grows_a_directory_and_writes_fragmented_sparse_extents() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let mut fs = writable(&mut bytes);
    let dir = fs.mkdir(ROOT_INO, "many", 0o755, (0, 0), TIME).unwrap();
    for index in 0..40 {
        let name = format!("entry-{index:03}-{}", "x".repeat(205));
        assert!(fs.create(dir, &name, 0o644, (0, 0), TIME).is_ok());
    }
    assert_eq!(fs.readdir(dir).unwrap().len(), 42);
    assert!(fs.stat(dir, 0).unwrap().st_size > i64::try_from(BLOCK).unwrap());
    let ino = fs.create(dir, "sparse", 0o600, (0, 0), TIME).unwrap();
    for index in (0..8u8).rev() {
        let at = u64::from(index) * (2 * BLOCK) as u64;
        assert_eq!(fs.write(ino, at, &[index + 1], TIME), Ok(1));
    }
    for index in 0..8u8 {
        let at = u64::from(index) * (2 * BLOCK) as u64;
        let mut value = [0];
        assert_eq!(fs.read(ino, at, &mut value), Ok(1));
        assert_eq!(value, [index + 1]);
    }
    assert_eq!(fs.stat(ino, 0).unwrap().st_blocks, 9 * 8);
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    fsck(&fixture, &bytes);
}

#[test]
fn stores_fast_and_block_backed_symlinks() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let mut fs = writable(&mut bytes);
    let short = fs
        .symlink(ROOT_INO, "fast", "sub/file", (1000, 100), TIME)
        .unwrap();
    let target = "part/".repeat(55);
    let long = fs
        .symlink(ROOT_INO, "slow", &target, (1000, 100), TIME)
        .unwrap();
    assert_eq!(fs.readlink(short), Ok("sub/file".into()));
    assert_eq!(fs.readlink(long), Ok(target.clone()));
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    fsck(&fixture, &bytes);
    assert_eq!(mount(&bytes).unwrap().readlink(long), Ok(target));
}

#[test]
fn a_large_extent_write_allocates_across_flex_block_groups() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let mut fs = writable(&mut bytes);
    let ino = fs
        .create(ROOT_INO, "large", 0o640, (1000, 100), TIME)
        .unwrap();
    let mut data = vec![0xab; 6 * 1024 * 1024];
    data[4 * 1024 * 1024] = 0xdf;
    assert_eq!(fs.write(ino, 0, &data, TIME), Ok(data.len()));
    let mut observed = vec![0; data.len()];
    assert_eq!(fs.read(ino, 0, &mut observed), Ok(data.len()));
    assert_eq!(observed, data);
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    fsck(&fixture, &bytes);
}

#[test]
fn initializing_unwritten_blocks_splits_the_extent_and_keeps_other_blocks_zero() {
    let fixture = Fixture::new();
    fs::File::create(fixture.root.join("unwritten"))
        .unwrap()
        .set_len(4 * BLOCK as u64)
        .unwrap();
    fixture.mkfs("");
    fixture.debugfs("fallocate /unwritten 0 3\n");
    let mut bytes = fixture.load();
    let mut fs = writable(&mut bytes);
    let ino = fs.lookup(ROOT_INO, "unwritten").unwrap();
    let original_sectors = fs.stat(ino, 0).unwrap().st_blocks;
    assert_eq!(
        fs.write(ino, BLOCK as u64 + 8, b"initialized", TIME),
        Ok(11)
    );
    let mut data = vec![0x5a; 4 * BLOCK];
    assert_eq!(fs.read(ino, 0, &mut data), Ok(data.len()));
    assert!(data[..BLOCK + 8].iter().all(|byte| *byte == 0));
    assert_eq!(&data[BLOCK + 8..BLOCK + 19], b"initialized");
    assert!(data[BLOCK + 19..].iter().all(|byte| *byte == 0));
    assert_eq!(fs.stat(ino, 0).unwrap().st_blocks, original_sectors);
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    fsck(&fixture, &bytes);
}

#[derive(Default)]
pub(super) struct CutState {
    pub(super) sectors: usize,
    pub(super) remaining: Option<usize>,
    pub(super) error: Option<i64>,
    pub(super) committed_at: Option<usize>,
}

pub(super) struct CutDisk<'a> {
    pub(super) disk: JournalDisk<'a>,
    pub(super) state: &'a std::cell::RefCell<CutState>,
    pub(super) journal: &'a [usize],
}

impl super::BlockDevice for CutDisk<'_> {
    fn read_sector(&mut self, lba: u32, dst: &mut [u8; super::SECTOR_SIZE]) -> Result<(), i64> {
        self.disk.read_sector(lba, dst)
    }

    fn write_sector(&mut self, lba: u32, data: &[u8; super::SECTOR_SIZE]) -> Result<(), i64> {
        let mut state = self.state.borrow_mut();
        let error = state.error.unwrap_or(-errno::EIO);
        if let Some(remaining) = &mut state.remaining {
            *remaining = remaining.checked_sub(1).ok_or(error)?;
        }
        self.disk.write_sector(lba, data)?;
        state.sectors += 1;
        let block = lba as usize / 8;
        if lba.is_multiple_of(8)
            && self.journal.contains(&block)
            && data[..8] == [0xc0, 0x3b, 0x39, 0x98, 0, 0, 0, 2]
        {
            let current = state.sectors;
            state.committed_at.get_or_insert(current);
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), i64> {
        self.disk.flush()
    }

    fn sector_count(&self) -> u64 {
        self.disk.sector_count()
    }
}

#[test]
fn a_partial_ordered_write_with_a_timeout_disables_the_writable_mount() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let state = std::cell::RefCell::new(CutState::default());
    let device = CutDisk {
        disk: disk(&mut bytes),
        state: &state,
        journal: &[],
    };
    let mut fs = Ext4Fs::mount(device, MountOptions::parse(false, "").unwrap())
        .ok()
        .unwrap();
    let ino = fs.create(ROOT_INO, "file", 0o600, (0, 0), TIME).unwrap();
    fs.sync(TIME.unix_seconds).unwrap();
    *state.borrow_mut() = CutState {
        remaining: Some(1),
        error: Some(-errno::ETIMEDOUT),
        ..CutState::default()
    };

    assert_eq!(
        fs.write(ino, 0, b"payload", TIME),
        Err(Error::Io(-errno::ETIMEDOUT))
    );
    assert_eq!(state.borrow().sectors, 1);
    assert_eq!(fs.stat(ino, 0).unwrap().st_size, 0);
    assert_eq!(fs.set_mode(ino, 0o640, TIME), Err(Error::ReadOnly));
    assert_eq!(
        fs.sync(TIME.unix_seconds),
        Err(Error::Io(-errno::ETIMEDOUT))
    );
}

#[test]
fn interrupted_namespace_commit_recovers_a_complete_tree_or_the_previous_root() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let original = fixture.load();
    let journal = super::image_blocks(&fixture, "<8>");
    let commit = |bytes: &mut [u8], cut| {
        let state = std::cell::RefCell::new(CutState::default());
        let device = CutDisk {
            disk: disk(bytes),
            state: &state,
            journal: &journal,
        };
        let mut fs = Ext4Fs::mount(device, MountOptions::parse(false, "").unwrap())
            .ok()
            .unwrap();
        let dir = fs.mkdir(ROOT_INO, "home", 0o755, (0, 0), TIME).unwrap();
        let ino = fs.create(dir, "persist", 0o600, (1000, 100), TIME).unwrap();
        assert_eq!(fs.write(ino, 0, b"durable", TIME), Ok(7));
        *state.borrow_mut() = CutState {
            remaining: cut,
            ..CutState::default()
        };
        let outcome = fs.sync(TIME.unix_seconds);
        if outcome.is_err() {
            assert_eq!(
                fs.create(dir, "later", 0o640, (0, 0), TIME),
                Err(Error::ReadOnly)
            );
        }
        (outcome, state.into_inner())
    };

    let mut reference = original.clone();
    let (result, trace) = commit(&mut reference, None);
    result.unwrap();
    let committed = trace.committed_at.unwrap();
    for cut in [
        0,
        1,
        committed - 1,
        committed,
        committed + 1,
        trace.sectors - 1,
        trace.sectors,
    ] {
        let mut image = original.clone();
        let (result, _) = commit(&mut image, Some(cut));
        assert_eq!(result.is_ok(), cut == trace.sectors);
        let mut fs = Ext4Fs::mount(disk(&mut image), MountOptions::parse(true, "").unwrap())
            .unwrap_or_else(|error| panic!("sector {cut}: {error}"));
        if cut < committed {
            assert_eq!(fs.lookup(ROOT_INO, "home"), Err(Error::Io(-errno::ENOENT)));
        } else {
            let dir = fs.lookup(ROOT_INO, "home").unwrap();
            let ino = fs.lookup(dir, "persist").unwrap();
            let mut data = [0; 7];
            assert_eq!(fs.read(ino, 0, &mut data), Ok(7));
            assert_eq!(&data, b"durable");
        }
        fsck(&fixture, &image);
    }
}

#[test]
fn clean_unmount_checkpoints_a_deferred_commit() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let mut fs = writable(&mut bytes);
    fs.defer_checkpoint_for_test();
    let ino = fs
        .create(ROOT_INO, "deferred", 0o600, (0, 0), TIME)
        .unwrap();
    fs.write(ino, 0, b"committed before checkpoint", TIME)
        .unwrap();
    fs.sync(TIME.unix_seconds).unwrap();
    assert_eq!(fs.lookup(ROOT_INO, "deferred"), Ok(ino));
    assert!(fs.unmount(TIME.unix_seconds).is_ok());
    fsck(&fixture, &bytes);
    let mut reader = Ext4Fs::mount(
        disk(&mut bytes),
        MountOptions::parse(true, "noload").unwrap(),
    )
    .unwrap();
    let ino = reader.lookup(ROOT_INO, "deferred").unwrap();
    let mut result = [0; 27];
    assert_eq!(reader.read(ino, 0, &mut result), Ok(result.len()));
    assert_eq!(&result, b"committed before checkpoint");
}

#[test]
fn fallocate_reserves_unwritten_blocks_handles_enospc_and_punches_holes() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    {
        let mut fs = writable(&mut bytes);
        let ino = fs.create(ROOT_INO, "alloc", 0o644, (0, 0), TIME).unwrap();

        // Mode 0: preallocate 3 blocks (12 KiB) -> st_size and st_blocks both grow, reads as zeros.
        fs.fallocate(ino, 0, 12_288, false, false, TIME).unwrap();
        let st = fs.stat(ino, 0).unwrap();
        assert_eq!(st.st_size, 12_288);
        assert_eq!(st.st_blocks, 24);
        let mut buf = [0xaa; 12_288];
        assert_eq!(fs.read(ino, 0, &mut buf), Ok(12_288));
        assert!(buf.iter().all(|&b| b == 0));

        // KEEP_SIZE past EOF reserves blocks without changing st_size.
        fs.fallocate(ino, 12_288, 8_192, true, false, TIME).unwrap();
        let st = fs.stat(ino, 0).unwrap();
        assert_eq!(st.st_size, 12_288);
        assert_eq!(st.st_blocks, 40);

        // Writing into preallocated unwritten extents initializes them without adding data blocks.
        let pattern = [0x5a; 12_288];
        assert_eq!(fs.write(ino, 0, &pattern, TIME), Ok(12_288));
        let st = fs.stat(ino, 0).unwrap();
        assert_eq!(st.st_size, 12_288);
        assert_eq!(st.st_blocks, 40);

        // Oversize fallocate fails with -ENOSPC and leaves size and blocks unchanged.
        let huge = (fs.statfs().f_bfree + 64) * 4096;
        assert_eq!(
            fs.fallocate(ino, 0, huge, false, false, TIME),
            Err(Error::Io(-errno::ENOSPC))
        );
        let st = fs.stat(ino, 0).unwrap();
        assert_eq!(st.st_size, 12_288);
        assert_eq!(st.st_blocks, 40);

        // PUNCH_HOLE | KEEP_SIZE across partial head, full interior block, and partial tail.
        fs.fallocate(ino, 2_048, 8_192, true, true, TIME).unwrap();
        let st = fs.stat(ino, 0).unwrap();
        assert_eq!(st.st_size, 12_288);
        assert_eq!(st.st_blocks, 32);
        assert_eq!(fs.read(ino, 0, &mut buf), Ok(12_288));
        assert!(buf[..2_048].iter().all(|&b| b == 0x5a));
        assert!(buf[2_048..10_240].iter().all(|&b| b == 0));
        assert!(buf[10_240..12_288].iter().all(|&b| b == 0x5a));

        // Punching unwritten extents past EOF frees those reserved blocks too.
        fs.fallocate(ino, 12_288, 8_192, true, true, TIME).unwrap();
        let st = fs.stat(ino, 0).unwrap();
        assert_eq!(st.st_size, 12_288);
        assert_eq!(st.st_blocks, 16);

        // Punching a single-block partial slice zeroes only that slice.
        fs.fallocate(ino, 100, 50, true, true, TIME).unwrap();
        assert_eq!(fs.read(ino, 0, &mut buf), Ok(12_288));
        assert!(buf[..100].iter().all(|&b| b == 0x5a));
        assert!(buf[100..150].iter().all(|&b| b == 0));
        assert!(buf[150..2_048].iter().all(|&b| b == 0x5a));

        // Punching the whole file frees all data blocks while keeping st_size.
        fs.fallocate(ino, 0, 12_288, true, true, TIME).unwrap();
        let st = fs.stat(ino, 0).unwrap();
        assert_eq!(st.st_size, 12_288);
        assert_eq!(st.st_blocks, 0);
        assert_eq!(fs.read(ino, 0, &mut buf), Ok(12_288));
        assert!(buf.iter().all(|&b| b == 0));

        // Zero-length fallocate is a no-op; directories return -EISDIR.
        assert_eq!(fs.fallocate(ino, 0, 0, false, false, TIME), Ok(()));
        assert_eq!(
            fs.fallocate(ROOT_INO, 0, 4096, false, false, TIME),
            Err(Error::Io(-errno::EISDIR))
        );
        // Re-preallocating an already-allocated range skips existing extents cleanly.
        fs.fallocate(ino, 0, 4096, false, false, TIME).unwrap();
        assert_eq!(fs.write(ino, 0, b"hi", TIME), Ok(2));
        fs.fallocate(ino, 0, 8192, false, false, TIME).unwrap();
        assert_eq!(fs.stat(ino, 0).unwrap().st_blocks, 16);

        fs.unmount(TIME.unix_seconds).unwrap();
    }
    fsck(&fixture, &bytes);
}

#[test]
fn fallocate_punch_hole_promotes_inline_extents_to_depth_one_and_collapses_when_emptied() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    {
        let mut fs = writable(&mut bytes);
        let ino = fs.create(ROOT_INO, "promote", 0o644, (0, 0), TIME).unwrap();
        let block = [0x3c; 4096];
        // Create 4 disjoint inline extents: logical blocks 0..3, 6..9, 12..15, 18..21.
        for start in [0_u64, 6, 12, 18] {
            for delta in 0..3 {
                assert_eq!(
                    fs.write(ino, (start + delta) * 4096, &block, TIME),
                    Ok(4096)
                );
            }
        }
        assert_eq!(fs.stat(ino, 0).unwrap().st_blocks, 12 * 8);

        // Punching the middle block (logical 7) splits the 2nd extent -> 5 extents -> depth 1!
        fs.fallocate(ino, 7 * 4096, 4096, true, true, TIME).unwrap();
        // 11 data blocks + 1 leaf block = 12 blocks (96 sectors).
        assert_eq!(fs.stat(ino, 0).unwrap().st_blocks, 12 * 8);
        let mut out = [0_u8; 4096];
        assert_eq!(fs.read(ino, 6 * 4096, &mut out), Ok(4096));
        assert!(out.iter().all(|&b| b == 0x3c));
        assert_eq!(fs.read(ino, 7 * 4096, &mut out), Ok(4096));
        assert!(out.iter().all(|&b| b == 0));
        assert_eq!(fs.read(ino, 8 * 4096, &mut out), Ok(4096));
        assert!(out.iter().all(|&b| b == 0x3c));

        // Punching the entire range frees all data blocks and the empty depth-1 leaf block.
        fs.fallocate(ino, 0, 21 * 4096, true, true, TIME).unwrap();
        let st = fs.stat(ino, 0).unwrap();
        assert_eq!(st.st_size, 21 * 4096);
        assert_eq!(st.st_blocks, 0);

        fs.unmount(TIME.unix_seconds).unwrap();
    }
    fsck(&fixture, &bytes);
}

#[test]
fn fallocate_enospc_after_inline_promotion_restores_root_and_free_blocks() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    {
        let mut fs = writable(&mut bytes);
        let ino = fs
            .create(ROOT_INO, "four_inline", 0o644, (0, 0), TIME)
            .unwrap();
        let filler = fs.create(ROOT_INO, "filler", 0o644, (0, 0), TIME).unwrap();
        let block = [0x22; 4096];
        // Four disjoint inline extents at logical blocks 0, 2, 4, 6.
        for logical in [0_u64, 2, 4, 6] {
            assert_eq!(fs.write(ino, logical * 4096, &block, TIME), Ok(4096));
        }
        // Drain free space down to exactly 2 free blocks.
        let free = fs.statfs().f_bfree;
        assert!(free > 4);
        let mut cursor = (free - 4) * 4096;
        fs.fallocate(filler, 0, cursor, true, false, TIME).unwrap();
        while fs.statfs().f_bfree > 2 {
            fs.fallocate(filler, cursor, 4096, true, false, TIME)
                .unwrap();
            cursor += 4096;
        }
        assert_eq!(fs.statfs().f_bfree, 2);

        let before = fs.stat(ino, 0).unwrap();
        // Request covers 2 holes (logical 1 and 3): step 1 promotes the inline root (+1 data
        // block, +1 leaf block -> 0 free blocks), then step 2 hits ENOSPC and must roll back
        // both the added data block and the promotion leaf.
        assert_eq!(
            fs.fallocate(ino, 4096, 3 * 4096, false, false, TIME),
            Err(Error::Io(-errno::ENOSPC))
        );
        let after = fs.stat(ino, 0).unwrap();
        assert_eq!(after.st_size, before.st_size);
        assert_eq!(after.st_blocks, before.st_blocks);
        assert_eq!(fs.statfs().f_bfree, 2);

        fs.unmount(TIME.unix_seconds).unwrap();
    }
    fsck(&fixture, &bytes);
}

#[test]
fn reused_inode_gets_new_generation_and_passes_e2fsck() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    {
        let mut fs = writable(&mut bytes);
        let first = fs.create(ROOT_INO, "first", 0o644, (0, 0), TIME).unwrap();
        let gen1 = fs.generation(first).unwrap();
        assert_ne!(gen1, 0);
        fs.unlink(ROOT_INO, "first", TIME).unwrap();

        let second = fs.create(ROOT_INO, "second", 0o644, (0, 0), TIME).unwrap();
        assert_eq!(second, first, "freed inode slot should be reused");
        let gen2 = fs.generation(second).unwrap();
        assert_ne!(
            gen2, gen1,
            "reused inode must carry a distinct generation (#465)"
        );

        let dir = fs.mkdir(ROOT_INO, "dir", 0o755, (0, 0), TIME).unwrap();
        assert_ne!(fs.generation(dir).unwrap(), 0);
        fs.unmount(TIME.unix_seconds).unwrap();
    }
    fsck(&fixture, &bytes);
}
