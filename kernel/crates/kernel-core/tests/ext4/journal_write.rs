use std::{fs, process::Command};

use kernel_core::jbd2::{CommitPolicy, Journal, JournalWriter};

use super::{
    BLOCK, BlockDevice, Ext4Fs, Fixture, MountOptions, SECTOR_SIZE, TestDisk, checked, edit_super,
    errno, image_blocks,
};

const SECTORS: u32 = 8;

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Write(u32),
    Flush,
}

struct Disk {
    bytes: Vec<u8>,
    events: Vec<Event>,
    writes_left: Option<usize>,
    flushes_left: Option<usize>,
}

impl Disk {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            events: Vec::new(),
            writes_left: None,
            flushes_left: None,
        }
    }

    fn block(&self, block: u32) -> &[u8] {
        let at = block as usize * BLOCK;
        &self.bytes[at..at + BLOCK]
    }
}

impl BlockDevice for Disk {
    fn read_sector(&mut self, lba: u32, dst: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        TestDisk(&self.bytes).read_sector(lba, dst)
    }

    fn write_sector(&mut self, lba: u32, src: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        if let Some(left) = &mut self.writes_left {
            *left = left.checked_sub(1).ok_or(-errno::EIO)?;
        }
        let at = lba as usize * SECTOR_SIZE;
        self.bytes
            .get_mut(at..at + SECTOR_SIZE)
            .ok_or(-errno::EIO)?
            .copy_from_slice(src);
        self.events.push(Event::Write(lba));
        Ok(())
    }

    fn flush(&mut self) -> Result<(), i64> {
        self.events.push(Event::Flush);
        if let Some(left) = &mut self.flushes_left {
            *left = left.checked_sub(1).ok_or(-errno::EIO)?;
        }
        Ok(())
    }

    fn sector_count(&self) -> u64 {
        TestDisk(&self.bytes).sector_count()
    }
}

struct JournalFixture {
    image: Fixture,
    log: Vec<u32>,
    home: Vec<u32>,
}

impl JournalFixture {
    fn new(blocks: usize) -> Self {
        let image = Fixture::new();
        fs::write(image.root.join("file"), vec![0x41; blocks * BLOCK]).unwrap();
        image.mkfs("");
        let blocks = |path| {
            image_blocks(&image, path)
                .into_iter()
                .map(|block| u32::try_from(block).unwrap())
                .collect()
        };
        let log = blocks("<8>");
        let home = blocks("/file");
        Self { image, log, home }
    }

    fn mkdisk(&self) -> Disk {
        Disk::new(self.image.load())
    }

    fn open(&self, disk: &mut Disk) -> Journal {
        let blocks = (disk.bytes.len() / BLOCK) as u64;
        Journal::open(disk, self.log.clone(), blocks).ok().unwrap()
    }

    fn writer(&self, disk: &mut Disk) -> JournalWriter {
        let journal = self.open(disk);
        journal
            .into_writer(disk, CommitPolicy { max_age_ns: 50 })
            .ok()
            .unwrap()
    }

    fn needs_recovery(disk: &mut Disk) {
        edit_super(&mut disk.bytes, |sb| sb[0x60] |= 4);
    }

    fn fsck(&self, disk: &Disk, replay: bool) -> Vec<u8> {
        fs::write(&self.image.image, &disk.bytes).unwrap();
        let mut command = Command::new("e2fsck");
        if replay {
            let output = command.arg("-fy").arg(&self.image.image).output().unwrap();
            assert!(
                matches!(output.status.code(), Some(0 | 1)),
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let mut check = Command::new("e2fsck");
        check.arg("-fn").arg(&self.image.image);
        checked(check);
        self.image.load()
    }
}

fn stage(writer: &mut JournalWriter, disk: &mut Disk, home: u32, data: &[u8; BLOCK]) {
    let mut step = writer.begin_step(1, 10).unwrap();
    *step.get_write(disk, home).unwrap() = *data;
    step.finish().unwrap();
}

fn read(writer: &JournalWriter, disk: &mut Disk, home: u32) -> [u8; BLOCK] {
    let mut data = [0; BLOCK];
    writer.read(disk, home, &mut data).unwrap();
    data
}

#[test]
fn enables_v3_and_flushes_in_commit_order() {
    let fixture = JournalFixture::new(1);
    let mut disk = fixture.mkdisk();
    let [superblock, descriptor, data, commit, ..] = fixture.log[..] else {
        panic!("short log")
    };
    let home = fixture.home[0];
    assert_eq!(&disk.block(superblock)[40..44], &[0; 4]);

    let mut writer = fixture.writer(&mut disk);
    assert_eq!(&disk.block(superblock)[40..44], &[0, 0, 0, 0x10]);
    assert_eq!(disk.block(superblock)[80], 4);
    assert_eq!(
        disk.events,
        [Event::Write(superblock * SECTORS), Event::Flush]
    );
    fixture.fsck(&disk, false);

    stage(&mut writer, &mut disk, home, &[0x55; BLOCK]);
    disk.events.clear();
    writer.commit(&mut disk, 100).unwrap();
    let mut expected = vec![Event::Flush, Event::Write(superblock * SECTORS)];
    for block in [descriptor, data, commit] {
        expected.extend((block * SECTORS..(block + 1) * SECTORS).map(Event::Write));
    }
    expected.push(Event::Flush);
    expected.extend((home * SECTORS..(home + 1) * SECTORS).map(Event::Write));
    expected.extend([
        Event::Flush,
        Event::Write(superblock * SECTORS),
        Event::Flush,
    ]);
    assert_eq!(disk.events, expected);
    assert_eq!(disk.block(home), [0x55; BLOCK]);
    assert_eq!(&disk.block(superblock)[28..32], &[0; 4]);
    fixture.fsck(&disk, false);
}

#[test]
fn rollback_restores_earlier_step_after_late_failure_and_counts_each_block_once() {
    let fixture = JournalFixture::new(3);
    let mut disk = fixture.mkdisk();
    let mut writer = fixture.writer(&mut disk);
    let a = fixture.home[0];
    let b = fixture.home[1];
    let c = fixture.home[2];
    stage(&mut writer, &mut disk, a, &[0x50; BLOCK]);

    let mut step = writer.begin_step(2, 11).unwrap();
    step.get_write(&mut disk, a).unwrap().fill(0x51);
    step.get_write(&mut disk, b).unwrap().fill(0x61);
    step.get_write(&mut disk, a).unwrap().fill(0x52);
    let mut observed = [0; BLOCK];
    step.read(&mut disk, a, &mut observed).unwrap();
    assert_eq!(observed, [0x52; BLOCK]);
    assert_eq!(step.get_write(&mut disk, c), Err(-errno::EIO));
    assert_eq!(step.finish(), Err(-errno::EIO));
    assert_eq!(read(&writer, &mut disk, a), [0x50; BLOCK]);
    assert_eq!(read(&writer, &mut disk, b), [0x41; BLOCK]);

    let mut cancelled = writer.begin_step(1, 12).unwrap();
    cancelled.get_write(&mut disk, b).unwrap().fill(0xa5);
    cancelled.abort();
    assert_eq!(read(&writer, &mut disk, b), [0x41; BLOCK]);
    assert!(!writer.needs_commit(59, 255));
    assert!(writer.needs_commit(60, 255));
    assert!(writer.needs_commit(12, 256));
    assert!(matches!(writer.begin_step(256, 12), Err(error) if error == -errno::ENOSPC));

    stage(&mut writer, &mut disk, c, &[0x90; BLOCK]);
    writer.commit(&mut disk, 100).unwrap();
    assert_eq!(disk.block(a), [0x50; BLOCK]);
    assert_eq!(disk.block(b), [0x41; BLOCK]);
    assert_eq!(disk.block(c), [0x90; BLOCK]);
}

#[test]
fn linux_replays_the_latest_deferred_transaction_including_escaped_data() {
    let fixture = JournalFixture::new(2);
    let mut disk = fixture.mkdisk();
    let mut writer = fixture.writer(&mut disk);
    JournalFixture::needs_recovery(&mut disk);
    writer.set_defer_checkpoint(true);
    let a = fixture.home[0];
    let b = fixture.home[1];

    stage(&mut writer, &mut disk, a, &[0x50; BLOCK]);
    writer.commit(&mut disk, 100).unwrap();
    assert_eq!(read(&writer, &mut disk, a), [0x50; BLOCK]);
    assert_eq!(disk.block(a), [0x41; BLOCK]);
    let mut escaped = [0x67; BLOCK];
    escaped[..4].copy_from_slice(&0xc03b_3998u32.to_be_bytes());
    stage(&mut writer, &mut disk, b, &escaped);
    writer.commit(&mut disk, 101).unwrap();
    assert_eq!(disk.block(a), [0x50; BLOCK]);
    assert_eq!(disk.block(b), [0x41; BLOCK]);
    assert_eq!(read(&writer, &mut disk, b), escaped);

    let reopened = fixture.open(&mut disk);
    let mut copy = Disk::new(disk.bytes.clone());
    let log = reopened.recover(&mut copy).unwrap();
    assert_eq!(log.transactions, 1);
    assert_eq!(log.blocks_replayed, 1);
    assert_eq!(copy.block(b), escaped);
    let fsck = Disk::new(fixture.fsck(&disk, true));
    assert_eq!(fsck.block(a), [0x50; BLOCK]);
    assert_eq!(fsck.block(b), escaped);

    writer.checkpoint(&mut disk).unwrap();
    assert_eq!(disk.block(b), escaped);
    assert_eq!(&disk.block(fixture.log[0])[28..32], &[0; 4]);
}

#[test]
fn full_reservation_replays_across_multiple_descriptor_blocks() {
    let fixture = JournalFixture::new(256);
    let mut disk = fixture.mkdisk();
    let mut writer = fixture.writer(&mut disk);
    JournalFixture::needs_recovery(&mut disk);
    writer.set_defer_checkpoint(true);
    assert_eq!(writer.max_blocks(), 256);
    let mut step = writer.begin_step(256, 0).unwrap();
    for (index, block) in (0u8..=255).zip(fixture.home.iter().copied()) {
        step.get_write(&mut disk, block).unwrap().fill(index);
    }
    step.finish().unwrap();
    assert!(writer.needs_commit(1, 1));
    writer.commit(&mut disk, 100).unwrap();
    let reference = Disk::new(fixture.fsck(&disk, true));
    let log = fixture.open(&mut disk).recover(&mut disk).unwrap();
    assert_eq!(log.blocks_replayed, 256);
    for (index, block) in (0u8..=255).zip(fixture.home.iter().copied()) {
        assert_eq!(disk.block(block), [index; BLOCK]);
        assert_eq!(disk.block(block), reference.block(block));
    }
}

#[test]
fn every_sector_cut_leaves_the_home_block_old_or_committed() {
    let fixture = JournalFixture::new(1);
    let home = fixture.home[0];
    // Anchor, descriptor, data, commit, checkpoint, and empty anchor.
    let commit_first_sector = 1 + 2 * SECTORS as usize;
    let total_sectors = 2 + 4 * SECTORS as usize;
    let mut baseline = fixture.mkdisk();
    let _ = fixture.writer(&mut baseline);
    JournalFixture::needs_recovery(&mut baseline);

    for cut in 0..=total_sectors {
        let mut disk = Disk::new(baseline.bytes.clone());
        let mut writer = fixture.writer(&mut disk);
        stage(&mut writer, &mut disk, home, &[0x90; BLOCK]);
        disk.writes_left = Some(cut);
        let result = writer.commit(&mut disk, 100);
        if cut < total_sectors {
            assert_eq!(result, Err(-errno::EIO));
            let event_count = disk.events.len();
            assert_eq!(writer.commit(&mut disk, 101), Err(-errno::EIO));
            assert_eq!(disk.events.len(), event_count, "cut after sector {cut}");
        } else {
            result.unwrap();
        }
        disk.writes_left = None;
        if let Err(error) = Ext4Fs::mount(&mut disk, MountOptions::parse(true, "").unwrap()) {
            panic!("sector cut {cut}: {error}");
        }
        let expected = if cut > commit_first_sector {
            0x90
        } else {
            0x41
        };
        assert_eq!(
            disk.block(home),
            [expected; BLOCK],
            "cut after sector {cut}"
        );
        assert_eq!(&disk.block(fixture.log[0])[28..32], &[0; 4]);
        fixture.fsck(&disk, false);
    }
}

#[test]
fn a_failed_flush_stops_before_crossing_the_next_durability_boundary() {
    let fixture = JournalFixture::new(2);
    let metadata = fixture.home[0];
    let ordered_data = fixture.home[1];
    let anchor = fixture.log[0];
    for (successful_flushes, expected_log_writes) in [(0, 0), (1, 1 + 3 * SECTORS as usize)] {
        let mut disk = fixture.mkdisk();
        let mut writer = fixture.writer(&mut disk);
        disk.events.clear();
        disk.flushes_left = Some(successful_flushes);
        // Filesystem ordered data is written independently of journal metadata.
        disk.write_sector(ordered_data * SECTORS, &[0x99; SECTOR_SIZE])
            .unwrap();
        stage(&mut writer, &mut disk, metadata, &[0x50; BLOCK]);
        assert_eq!(writer.commit(&mut disk, 100), Err(-errno::EIO));
        let count = disk
            .events
            .iter()
            .filter(|event| matches!(event, Event::Write(_)))
            .count();
        assert_eq!(count, expected_log_writes + 1);
        assert_eq!(disk.block(metadata), [0x41; BLOCK]);
        assert_eq!(
            &disk.block(ordered_data)[..SECTOR_SIZE],
            &[0x99; SECTOR_SIZE]
        );
        assert_eq!(
            disk.block(anchor)[28..32] == [0; 4],
            successful_flushes == 0
        );
        assert_eq!(writer.checkpoint(&mut disk), Err(-errno::EIO));
        assert!(matches!(writer.begin_step(1, 20), Err(error) if error == -errno::EIO));
    }
}

#[test]
fn plain_dirty_journal_must_be_replayed_before_v3_initialization() {
    let fixture = JournalFixture::new(1);
    let home = fixture.home[0];
    let data = fixture.image.dir.join("replacement");
    fs::write(&data, [0x72; BLOCK]).unwrap();
    fixture
        .image
        .debugfs(&format!("jo\njw -b {home} {}\njc\n", data.display()));
    let mut disk = fixture.mkdisk();
    let log = fixture.open(&mut disk);
    assert!(
        matches!(log.into_writer(&mut disk, CommitPolicy::default()), Err(error) if error == -errno::EUCLEAN)
    );
    assert_eq!(disk.events, []);

    if let Err(error) = Ext4Fs::mount(&mut disk, MountOptions::parse(true, "").unwrap()) {
        panic!("plain journal recovery failed: {error}");
    }
    assert_eq!(disk.block(home), [0x72; BLOCK]);
    let mut writer = fixture.writer(&mut disk);
    JournalFixture::needs_recovery(&mut disk);
    writer.set_defer_checkpoint(true);
    stage(&mut writer, &mut disk, home, &[0x79; BLOCK]);
    writer.commit(&mut disk, 102).unwrap();
    let image = Disk::new(fixture.fsck(&disk, true));
    assert_eq!(image.block(home), [0x79; BLOCK]);
}

#[test]
fn linux_and_rust_replay_an_inode_table_update_to_the_same_bytes() {
    let fixture = JournalFixture::new(1);
    let mut disk = fixture.mkdisk();
    let mut fs = super::mount(&disk.bytes).unwrap();
    let number = fs.lookup(super::ROOT_INO, "file").unwrap();
    let at = super::inode_offset(&fs, number);
    let home = u32::try_from(at / BLOCK).unwrap();
    let mut modified = disk.bytes.clone();
    let new_mode = 0x8180u16;
    modified[at..at + 2].copy_from_slice(&new_mode.to_le_bytes());
    super::seal_inode(&mut modified, at, number);
    let offset = home as usize * BLOCK;
    let inode_table = modified[offset..offset + BLOCK].try_into().unwrap();

    let mut writer = fixture.writer(&mut disk);
    JournalFixture::needs_recovery(&mut disk);
    writer.set_defer_checkpoint(true);
    stage(&mut writer, &mut disk, home, inode_table);
    writer.commit(&mut disk, 100).unwrap();

    let linux = Disk::new(fixture.fsck(&disk, true));
    let mut mounted = Ext4Fs::mount(&mut disk, MountOptions::parse(true, "").unwrap())
        .ok()
        .unwrap();
    assert_eq!(
        mounted.stat(number, 0).unwrap().st_mode,
        u32::from(new_mode)
    );
    assert_eq!(disk.block(home), linux.block(home));
    fixture.fsck(&disk, false);
}
