use std::fs;

use kernel_core::ext4::{Error, Ext4Fs, MountOptions};

use super::{
    BLOCK, Fixture, ROOT_INO, errno,
    mutation::{TIME, disk, fsck, writable},
};

#[test]
fn truncates_extents_across_groups_and_zeros_the_old_tail() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let mut fs = writable(&mut bytes);
    let initial = fs.statfs().f_bfree;
    let ino = fs.create(ROOT_INO, "file", 0o600, (0, 0), TIME).unwrap();
    let data = vec![0x63; 6 * 1024 * 1024];
    assert_eq!(fs.write(ino, 0, &data, TIME), Ok(data.len()));
    fs.truncate(ino, 17, TIME).unwrap();
    assert_eq!(fs.statfs().f_bfree, initial - 1);
    fs.truncate(ino, 2 * BLOCK as u64, TIME).unwrap();
    let mut data = vec![0x88; 2 * BLOCK];
    assert_eq!(fs.read(ino, 0, &mut data), Ok(data.len()));
    assert_eq!(&data[..17], &[0x63; 17]);
    assert!(data[17..].iter().all(|&byte| byte == 0));
    fs.truncate(ino, 0, TIME).unwrap();
    assert_eq!(fs.statfs().f_bfree, initial);
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    fsck(&fixture, &bytes);
}

#[test]
fn truncating_a_fragmented_file_returns_the_extent_leaf() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let mut fs = writable(&mut bytes);
    let before = fs.statfs().f_bfree;
    let ino = fs
        .create(ROOT_INO, "fragmented", 0o644, (0, 0), TIME)
        .unwrap();
    for index in 0..15 {
        assert_eq!(
            fs.write(ino, index * 2 * BLOCK as u64, b"leaf", TIME),
            Ok(4)
        );
    }
    assert_eq!(fs.statfs().f_bfree, before - 16);
    fs.truncate(ino, 0, TIME).unwrap();
    assert_eq!(fs.statfs().f_bfree, before);
    assert_eq!(fs.stat(ino, 0).unwrap().st_blocks, 0);
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    fsck(&fixture, &bytes);
}

#[test]
fn unlink_preserves_two_open_descriptions_until_the_last_release() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let mut fs = writable(&mut bytes);
    let initial = fs.statfs();
    let ino = fs.create(ROOT_INO, "held", 0o600, (0, 0), TIME).unwrap();
    assert_eq!(fs.write(ino, 0, b"readable", TIME), Ok(8));
    fs.hold(ino).unwrap();
    fs.hold(ino).unwrap();
    fs.unlink(ROOT_INO, "held", TIME).unwrap();
    assert_eq!(fs.lookup(ROOT_INO, "held"), Err(Error::Io(-errno::ENOENT)));
    assert_eq!(fs.stat(ino, 0).unwrap().st_nlink, 0);
    let mut data = [0; 8];
    fs.release(ino, TIME).unwrap();
    assert_eq!(fs.read(ino, 0, &mut data), Ok(8));
    assert_eq!(&data, b"readable");
    fs.release(ino, TIME).unwrap();
    assert!(fs.stat(ino, 0).is_err());
    assert_eq!(fs.statfs().f_bfree, initial.f_bfree);
    assert_eq!(fs.statfs().f_ffree, initial.f_ffree);
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    fsck(&fixture, &bytes);
}

#[test]
fn a_fresh_read_only_mount_reclaims_multiple_persisted_orphans() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let free;
    {
        let mut fs = writable(&mut bytes);
        free = fs.statfs();
        for file in ["one", "two"] {
            let ino = fs.create(ROOT_INO, file, 0o600, (0, 0), TIME).unwrap();
            assert_eq!(fs.write(ino, 0, b"reclaim me", TIME), Ok(10));
            fs.hold(ino).unwrap();
            fs.unlink(ROOT_INO, file, TIME).unwrap();
        }
        assert_eq!(fs.statfs().f_bfree, free.f_bfree - 2);
        fs.sync(TIME.unix_seconds).unwrap();
    }
    assert_ne!(&bytes[1024 + 0xe8..1024 + 0xec], &[0; 4]);
    let mut fs = Ext4Fs::mount(disk(&mut bytes), MountOptions::parse(true, "").unwrap())
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(fs.statfs().f_bfree, free.f_bfree);
    assert_eq!(fs.statfs().f_ffree, free.f_ffree);
    assert_eq!(fs.lookup(ROOT_INO, "one"), Err(Error::Io(-errno::ENOENT)));
    assert_eq!(fs.lookup(ROOT_INO, "two"), Err(Error::Io(-errno::ENOENT)));
    assert_eq!(
        fs.create(ROOT_INO, "denied", 0o600, (0, 0), TIME),
        Err(Error::ReadOnly)
    );
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    assert_eq!(&bytes[1024 + 0xe8..1024 + 0xec], &[0; 4]);
    fsck(&fixture, &bytes);
}

#[test]
fn dropping_one_linux_hard_link_keeps_the_shared_inode_and_xattr() {
    let fixture = Fixture::new();
    fs::write(fixture.root.join("first"), b"linux file").unwrap();
    fixture.mkfs("");
    let value = fixture.dir.join("value");
    fs::write(&value, vec![0x33; 512]).unwrap();
    fixture.debugfs(&format!(
        "ln /first /second\nsif /first links_count 2\nea_set -f {} /first user.test\n",
        value.display(),
    ));
    let mut bytes = fixture.load();
    let mut fs = writable(&mut bytes);
    let ino = fs.lookup(ROOT_INO, "first").unwrap();
    let before = fs.statfs();
    assert_eq!(fs.stat(ino, 0).unwrap().st_blocks, 16);
    fs.unlink(ROOT_INO, "first", TIME).unwrap();
    assert_eq!(fs.lookup(ROOT_INO, "second"), Ok(ino));
    assert_eq!(fs.stat(ino, 0).unwrap().st_nlink, 1);
    assert_eq!(fs.statfs().f_bfree, before.f_bfree);
    fs.unlink(ROOT_INO, "second", TIME).unwrap();
    assert_eq!(fs.statfs().f_bfree, before.f_bfree + 2);
    assert_eq!(fs.statfs().f_ffree, before.f_ffree + 1);
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    fsck(&fixture, &bytes);
}

#[test]
fn removing_an_empty_directory_reclaims_its_inode_and_updates_the_parent() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let mut fs = writable(&mut bytes);
    let before = fs.statfs();
    let links = fs.stat(ROOT_INO, 0).unwrap().st_nlink;
    let dir = fs.mkdir(ROOT_INO, "dir", 0o750, (0, 0), TIME).unwrap();
    fs.create(dir, "child", 0o600, (0, 0), TIME).unwrap();
    assert_eq!(
        fs.rmdir(ROOT_INO, "dir", TIME),
        Err(Error::Io(-errno::ENOTEMPTY))
    );
    assert_eq!(
        fs.unlink(ROOT_INO, "dir", TIME),
        Err(Error::Io(-errno::EISDIR))
    );
    fs.unlink(dir, "child", TIME).unwrap();
    fs.rmdir(ROOT_INO, "dir", TIME).unwrap();
    assert_eq!(fs.stat(ROOT_INO, 0).unwrap().st_nlink, links);
    assert_eq!(fs.statfs().f_bfree, before.f_bfree);
    assert_eq!(fs.statfs().f_ffree, before.f_ffree);
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    fsck(&fixture, &bytes);
}

#[test]
fn renames_a_file_in_place_and_replaces_an_open_target_across_directories() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let mut fs = writable(&mut bytes);
    let left = fs.mkdir(ROOT_INO, "left", 0o755, (0, 0), TIME).unwrap();
    let right = fs.mkdir(ROOT_INO, "right", 0o755, (0, 0), TIME).unwrap();
    let source = fs.create(left, "old", 0o600, (0, 0), TIME).unwrap();
    let victim = fs.create(right, "target", 0o600, (0, 0), TIME).unwrap();
    fs.write(source, 0, b"source", TIME).unwrap();
    fs.write(victim, 0, b"victim", TIME).unwrap();
    fs.rename(left, "old", left, "renamed", TIME).unwrap();
    assert_eq!(fs.lookup(left, "renamed"), Ok(source));
    assert_eq!(fs.lookup(left, "old"), Err(Error::Io(-errno::ENOENT)));
    fs.hold(victim).unwrap();
    fs.rename(left, "renamed", right, "target", TIME).unwrap();
    assert_eq!(fs.lookup(left, "renamed"), Err(Error::Io(-errno::ENOENT)));
    assert_eq!(fs.lookup(right, "target"), Ok(source));
    let mut bytes_read = [0; 6];
    assert_eq!(fs.read(victim, 0, &mut bytes_read), Ok(6));
    assert_eq!(&bytes_read, b"victim");
    assert_eq!(fs.read(source, 0, &mut bytes_read), Ok(6));
    assert_eq!(&bytes_read, b"source");
    assert_eq!(fs.stat(victim, 0).unwrap().st_nlink, 0);
    fs.release(victim, TIME).unwrap();
    assert!(fs.stat(victim, 0).is_err());
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    fsck(&fixture, &bytes);
}

#[test]
fn moves_a_directory_and_updates_parent_links_and_dotdot() {
    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let mut fs = writable(&mut bytes);
    let left = fs.mkdir(ROOT_INO, "left", 0o755, (0, 0), TIME).unwrap();
    let right = fs.mkdir(ROOT_INO, "right", 0o755, (0, 0), TIME).unwrap();
    let source = fs.mkdir(left, "child", 0o750, (0, 0), TIME).unwrap();
    fs.mkdir(right, "empty", 0o750, (0, 0), TIME).unwrap();
    fs.create(source, "keep", 0o600, (0, 0), TIME).unwrap();
    assert_eq!(
        fs.rename(ROOT_INO, "left", source, "self", TIME),
        Err(Error::Io(-errno::EINVAL))
    );
    assert_eq!(
        fs.rename(right, "empty", left, "child", TIME),
        Err(Error::Io(-errno::ENOTEMPTY))
    );
    let left_links = fs.stat(left, 0).unwrap().st_nlink;
    let right_links = fs.stat(right, 0).unwrap().st_nlink;
    fs.rename(left, "child", right, "empty", TIME).unwrap();
    assert_eq!(fs.parent(source), Ok(right));
    assert_eq!(fs.stat(left, 0).unwrap().st_nlink, left_links - 1);
    assert_eq!(fs.stat(right, 0).unwrap().st_nlink, right_links);
    assert_eq!(fs.lookup(right, "empty"), Ok(source));
    assert!(fs.lookup(source, "keep").is_ok());
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    fsck(&fixture, &bytes);
}

#[test]
fn interruption_during_truncate_is_reclaimed_on_the_next_mount() {
    use super::mutation::{CutDisk, CutState};
    use std::cell::RefCell;

    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut original = fixture.load();
    let mut fs = writable(&mut original);
    let ino = fs.create(ROOT_INO, "file", 0o600, (0, 0), TIME).unwrap();
    let old_size = 6 * 1024 * 1024;
    let data = vec![0x21; old_size];
    fs.write(ino, 0, &data, TIME).unwrap();
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    let baseline = original.clone();
    fs::write(&fixture.image, &baseline).unwrap();
    let journal = super::image_blocks(&fixture, "<8>");
    let truncate = |bytes: &mut [u8], limit| {
        let state = RefCell::new(CutState::default());
        let device = CutDisk {
            disk: disk(bytes),
            state: &state,
            journal: &journal,
        };
        let mut fs = Ext4Fs::mount(device, MountOptions::parse(false, "").unwrap())
            .ok()
            .unwrap();
        *state.borrow_mut() = CutState {
            remaining: limit,
            ..CutState::default()
        };
        let result = fs.truncate(ino, 5, TIME);
        drop(fs);
        (result, state.into_inner())
    };
    let (result, trace) = truncate(&mut original, None);
    result.unwrap();
    let committed = trace.committed_at.unwrap();
    assert!(trace.sectors > committed + 30);
    for cut in [
        0,
        committed - 1,
        committed,
        committed + 1,
        committed + 30,
        trace.sectors - 1,
    ] {
        let mut image = baseline.clone();
        assert!(truncate(&mut image, Some(cut)).0.is_err());
        let mut fs = Ext4Fs::mount(disk(&mut image), MountOptions::parse(true, "").unwrap())
            .unwrap_or_else(|error| panic!("recovering cut at {cut}: {error}"));
        let size = if cut < committed { old_size } else { 5 };
        assert_eq!(
            fs.stat(ino, 0).unwrap().st_size,
            i64::try_from(size).unwrap()
        );
        let mut read = vec![0; size];
        assert_eq!(fs.read(ino, 0, &mut read), Ok(size));
        assert!(read.iter().all(|&byte| byte == 0x21), "cut {cut}");
        fs.unmount(TIME.unix_seconds).ok().unwrap();
        fsck(&fixture, &image);
    }
}

#[test]
fn timestamp_changes_preserve_nanoseconds_and_rollback_invalid_pairs() {
    use kernel_core::abi::Timespec;

    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let mut fs = writable(&mut bytes);
    let file = fs.create(ROOT_INO, "file", 0o644, (0, 0), TIME).unwrap();
    let accessed = Timespec {
        tv_sec: -302,
        tv_nsec: 123_456_789,
    };
    let modified = Timespec {
        tv_sec: 2_500_000_000,
        tv_nsec: 999_999_999,
    };
    fs.set_times(file, Some(accessed), Some(modified), TIME)
        .unwrap();
    fs.link(file, ROOT_INO, "alias", TIME).unwrap();
    let linked_stat = fs.stat(file, 0).unwrap();
    assert_eq!(
        (linked_stat.st_mtime, linked_stat.st_mtime_nsec),
        (modified.tv_sec, modified.tv_nsec)
    );
    let alias = fs.lookup(ROOT_INO, "alias").unwrap();
    fs.set_times(file, Some(accessed), None, TIME).unwrap();
    fs.set_times(alias, None, Some(modified), TIME).unwrap();
    let invalid = Timespec {
        tv_sec: 0,
        tv_nsec: 1_000_000_000,
    };
    assert_eq!(
        fs.set_times(file, Some(modified), Some(invalid), TIME),
        Err(Error::Io(-errno::EINVAL))
    );
    let stat = fs.stat(file, 0).unwrap();
    assert_eq!(
        (stat.st_atime, stat.st_atime_nsec),
        (accessed.tv_sec, accessed.tv_nsec)
    );
    assert_eq!(
        (stat.st_mtime, stat.st_mtime_nsec),
        (modified.tv_sec, modified.tv_nsec)
    );
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    fsck(&fixture, &bytes);
}

#[test]
fn deleting_one_inode_decrements_a_shared_xattr_refcount() {
    let fixture = Fixture::new();
    fs::write(fixture.root.join("first"), b"a").unwrap();
    fs::write(fixture.root.join("second"), b"b").unwrap();
    fixture.mkfs("");
    let value = fixture.dir.join("value");
    fs::write(&value, vec![0x44; 512]).unwrap();
    fixture.debugfs(&format!("ea_set -f {} /first user.test\n", value.display()));
    let mut bytes = fixture.load();
    let (second, first_at, second_at) = {
        let mut fs = super::mount(&bytes).unwrap();
        let first = fs.lookup(ROOT_INO, "first").unwrap();
        let second = fs.lookup(ROOT_INO, "second").unwrap();
        (
            second,
            super::inode_offset(&fs, first),
            super::inode_offset(&fs, second),
        )
    };
    let raw = &bytes[first_at + 104..first_at + 108];
    let block = u32::from_le_bytes(raw.try_into().unwrap());
    assert_ne!(block, 0);
    super::field(&mut bytes, second_at + 104, block);
    super::field(&mut bytes, second_at + 28, 16);
    super::seal_inode(&mut bytes, second_at, second);
    let seed = hatos_fsprobe::crc32c_raw(u32::MAX, &bytes[1024 + 104..1024 + 120]);
    let at = block as usize * BLOCK;
    let raw = &mut bytes[at..at + BLOCK];
    super::field(raw, 4, 2);
    super::field(raw, 16, 0);
    let checksum = hatos_fsprobe::crc32c_raw(
        hatos_fsprobe::crc32c_raw(seed, &u64::from(block).to_le_bytes()),
        raw,
    );
    super::field(raw, 16, checksum);
    fsck(&fixture, &bytes);

    let mut fs = writable(&mut bytes);
    let free_before = fs.statfs().f_bfree;
    fs.unlink(ROOT_INO, "first", TIME).unwrap();
    assert_eq!(fs.statfs().f_bfree, free_before + 1);
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    assert_eq!(&bytes[at + 4..at + 8], &1u32.to_le_bytes());
    fsck(&fixture, &bytes);
}

#[test]
fn interrupted_rename_recovers_both_names_or_the_complete_replacement() {
    use super::mutation::{CutDisk, CutState};
    use std::cell::RefCell;

    let fixture = Fixture::new();
    fixture.mkfs("");
    let mut bytes = fixture.load();
    let mut fs = writable(&mut bytes);
    let left = fs.mkdir(ROOT_INO, "left", 0o755, (0, 0), TIME).unwrap();
    let right = fs.mkdir(ROOT_INO, "right", 0o755, (0, 0), TIME).unwrap();
    let source = fs.create(left, "source", 0o600, (0, 0), TIME).unwrap();
    let victim = fs.create(right, "target", 0o600, (0, 0), TIME).unwrap();
    fs.write(source, 0, b"new", TIME).unwrap();
    fs.write(victim, 0, b"old", TIME).unwrap();
    fs.unmount(TIME.unix_seconds).ok().unwrap();
    let original = bytes.clone();
    fs::write(&fixture.image, &bytes).unwrap();
    let journal = super::image_blocks(&fixture, "<8>");
    let rename = |bytes: &mut [u8], limit| {
        let state = RefCell::new(CutState::default());
        let device = CutDisk {
            disk: disk(bytes),
            state: &state,
            journal: &journal,
        };
        let mut fs = Ext4Fs::mount(device, MountOptions::parse(false, "").unwrap())
            .ok()
            .unwrap();
        fs.hold(victim).unwrap();
        fs.rename(left, "source", right, "target", TIME).unwrap();
        *state.borrow_mut() = CutState {
            remaining: limit,
            ..CutState::default()
        };
        let result = fs.sync(TIME.unix_seconds);
        drop(fs);
        (result, state.into_inner())
    };
    let (result, trace) = rename(&mut bytes, None);
    result.unwrap();
    let committed = trace.committed_at.unwrap();
    for cut in [committed - 1, committed, committed + 1, trace.sectors - 1] {
        let mut image = original.clone();
        assert!(rename(&mut image, Some(cut)).0.is_err());
        let mut fs = Ext4Fs::mount(disk(&mut image), MountOptions::parse(true, "").unwrap())
            .unwrap_or_else(|error| panic!("recovering cut at {cut}: {error}"));
        let durable = cut >= committed;
        assert_eq!(
            fs.lookup(left, "source"),
            if durable {
                Err(Error::Io(-errno::ENOENT))
            } else {
                Ok(source)
            }
        );
        let target = fs.lookup(right, "target").unwrap();
        assert_eq!(target, if durable { source } else { victim });
        let mut data = [0; 3];
        assert_eq!(fs.read(target, 0, &mut data), Ok(3));
        assert_eq!(&data, if durable { b"new" } else { b"old" });
        fs.unmount(TIME.unix_seconds).ok().unwrap();
        fsck(&fixture, &image);
    }
}
