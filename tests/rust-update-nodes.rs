//! AArch64 fixture run by the A/B update nodes QEMU smoke (issue #93, track K).
//!
//! Boots with `hatos.root=LABEL=hatos-root-a hatos.wdt_sim=1 hatos.confirm_window=30`
//! on a synthetic MBR card (p1 FAT, p2/p3 slots, p4 data, each 4 MiB).

use std::{
    ffi::c_int,
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    net::UdpSocket,
    os::fd::AsRawFd,
    os::unix::fs::FileExt,
    thread::sleep,
    time::Duration,
};

unsafe extern "C" {
    fn setresuid(real: u32, effective: u32, saved: u32) -> c_int;
}

#[repr(C)]
struct IoVec {
    base: *mut u8,
    len: usize,
}

#[repr(C)]
struct MsgHdr {
    name: *mut u8,
    namelen: u32,
    iov: *mut IoVec,
    iovlen: usize,
    control: *mut u8,
    controllen: usize,
    flags: c_int,
}

unsafe extern "C" {
    fn recvmsg(fd: c_int, message: *mut MsgHdr, flags: c_int) -> isize;
}

const SECTOR: u64 = 512;
const P3_START: u64 = 18432 * SECTOR;
const P3_SIZE: u64 = 8192 * SECTOR;
const EIO: i32 = 5;
const EACCES: i32 = 13;
const EBUSY: i32 = 16;
const ENOSPC: i32 = 28;

fn open_rw(path: &str) -> std::io::Result<File> {
    OpenOptions::new().read(true).write(true).open(path)
}

fn expect_errno<T>(result: std::io::Result<T>, errno: i32, what: &str) {
    match result {
        Ok(_) => panic!("{what}: expected errno {errno}, got success"),
        Err(error) => assert_eq!(error.raw_os_error(), Some(errno), "{what}: {error}"),
    }
}

fn watchdog() -> (u8, u64) {
    let mut text = String::new();
    File::open("/dev/watchdog")
        .expect("open /dev/watchdog")
        .read_to_string(&mut text)
        .unwrap();
    let mut fields = text.trim_end().split(' ');
    let armed = fields.next().and_then(|f| f.strip_prefix("armed=")).unwrap();
    let remaining = fields
        .next()
        .and_then(|f| f.strip_prefix("remaining_ms="))
        .unwrap();
    assert!(text.ends_with('\n'), "status ends with a newline: {text:?}");
    (armed.parse().unwrap(), remaining.parse().unwrap())
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn disk_bytes(offset: u64, len: usize) -> Vec<u8> {
    let disk = File::open("/dev/mmcblk0").expect("open whole disk read-only");
    let mut out = vec![0; len];
    disk.read_exact_at(&mut out, offset).unwrap();
    out
}

fn watchdog_window() {
    let (armed, first) = watchdog();
    assert_eq!(armed, 1, "simulated takeover arms the window");
    assert!(first > 0 && first <= 30_000, "window 30 s, got {first} ms");
    sleep(Duration::from_millis(1_500));
    let (_, aged) = watchdog();
    assert!(aged < first - 1_000, "window counts down: {first} -> {aged}");
    let mut node = OpenOptions::new().write(true).open("/dev/watchdog").unwrap();
    node.write_all(b"x").unwrap();
    let (armed, extended) = watchdog();
    assert_eq!(armed, 1);
    assert!(extended > aged + 1_000, "keepalive extends: {aged} -> {extended}");
    // Let the window end: remaining stays at zero and a late keepalive fails.
    sleep(Duration::from_millis(extended + 600));
    assert_eq!(watchdog(), (1, 0), "expired window");
    expect_errno(node.write(b"x"), EIO, "keepalive after the window ended");
    // The confirm path still disarms.
    node.write_all(b"V").unwrap();
    assert_eq!(watchdog(), (0, 0), "V disarms");
    node.write_all(b"x").unwrap();
    assert_eq!(watchdog(), (0, 0), "keepalive does not re-arm");
    println!("WATCHDOG PASS");
}

fn slot_refusals() {
    for (path, errno) in [
        ("/dev/mmcblk0p2", EBUSY),
        ("/dev/mmcblk0p1", EACCES),
        ("/dev/mmcblk0p4", EACCES),
        ("/dev/mmcblk0", EACCES),
    ] {
        expect_errno(
            OpenOptions::new().write(true).open(path),
            errno,
            &format!("write open of {path}"),
        );
        expect_errno(open_rw(path), errno, &format!("read-write open of {path}"));
    }
    // Reading the running slot stays allowed.
    File::open("/dev/mmcblk0p2").expect("read-only open of the running slot");
    println!("SLOT REFUSAL PASS");
}

fn slot_writes() {
    let before_p4 = disk_bytes(26624 * SECTOR, 4096);
    let before_p1 = disk_bytes(2048 * SECTOR, 4096);
    let mut slot = open_rw("/dev/mmcblk0p3").expect("open inactive slot");
    expect_errno(open_rw("/dev/mmcblk0p3"), EBUSY, "second writer");
    // One large write(2) must complete in full (the dd finding in #93).
    let big = pattern(300 * 1024 + 77, 1);
    assert_eq!(slot.write(&big).unwrap(), big.len(), "no short write");
    slot.sync_all().unwrap();
    let mut back = vec![0; big.len()];
    slot.read_exact_at(&mut back, 0).unwrap();
    assert_eq!(back, big, "slot read-back");
    assert_eq!(disk_bytes(P3_START, big.len()), big, "whole-disk view");
    // pwrite at an odd offset crossing sectors.
    let mid = pattern(5_000, 9);
    slot.write_all_at(&mid, 1_000_003).unwrap();
    assert_eq!(disk_bytes(P3_START + 1_000_003, mid.len()), mid);
    // Bounds: a write crossing or starting at the end fails and writes nothing.
    let tail_before = disk_bytes(P3_START + P3_SIZE - 100, 100);
    expect_errno(slot.write_at(&[0xee; 512], P3_SIZE - 100), ENOSPC, "crossing the end");
    expect_errno(slot.write_at(&[0xee; 1], P3_SIZE), ENOSPC, "at the end");
    assert_eq!(disk_bytes(P3_START + P3_SIZE - 100, 100), tail_before);
    slot.seek(SeekFrom::Start(P3_SIZE - 10)).unwrap();
    expect_errno(slot.write(&[0xee; 20]), ENOSPC, "sequential write crossing the end");
    // The writes stayed inside p3.
    assert_eq!(disk_bytes(26624 * SECTOR, 4096), before_p4, "p4 untouched");
    assert_eq!(disk_bytes(2048 * SECTOR, 4096), before_p1, "p1 untouched");
    assert_eq!(disk_bytes(P3_START - 4096, 4096), disk_bytes(18432 * SECTOR - 4096, 4096));
    assert_eq!(disk_bytes(P3_START - 512, 512), vec![0; 512], "p2 tail untouched");
    drop(slot);
    open_rw("/dev/mmcblk0p3").expect("claim released on close");
    println!("SLOT WRITE PASS");
}

fn bootenv() {
    const COPY0: u64 = 0x20000;
    const COPY1: u64 = 0x80000;
    let mut env = open_rw("/dev/hatos-bootenv").expect("open bootenv");
    assert_eq!(env.seek(SeekFrom::End(0)).unwrap(), 32_768, "two 16 KiB copies");
    env.seek(SeekFrom::Start(0)).unwrap();
    let both = pattern(32_768, 3);
    assert_eq!(env.write(&both).unwrap(), both.len());
    env.sync_all().unwrap();
    assert_eq!(disk_bytes(COPY0, 16_384), both[..16_384]);
    assert_eq!(disk_bytes(COPY1, 16_384), both[16_384..]);
    // Nothing outside the two copies changed.
    assert_eq!(disk_bytes(COPY0 - 512, 512), vec![0; 512]);
    assert_eq!(disk_bytes(COPY0 + 16_384, 512), vec![0; 512]);
    assert_eq!(disk_bytes(COPY1 - 512, 512), vec![0; 512]);
    assert_eq!(disk_bytes(COPY1 + 16_384, 512), vec![0; 512]);
    let mut back = vec![0; 32_768];
    env.read_exact_at(&mut back, 0).unwrap();
    assert_eq!(back, both, "bootenv read-back");
    // A write across the copy boundary lands in both copies.
    env.write_all_at(&[0x5a; 1_000], 16_000).unwrap();
    assert_eq!(disk_bytes(COPY0 + 16_000, 384), vec![0x5a; 384]);
    assert_eq!(disk_bytes(COPY1, 616), vec![0x5a; 616]);
    // Writes past the end fail without writing anything.
    expect_errno(env.write_at(&[0xee; 100], 32_700), ENOSPC, "past the node end");
    assert_eq!(disk_bytes(COPY1 + 16_384 - 68, 68), back[32_700..], "tail intact");
    println!("BOOTENV PASS");
}

fn recvmsg_reports_ipv4_sender() {
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    sender
        .send_to(b"update", receiver.local_addr().unwrap())
        .unwrap();
    let mut address = [0u8; 32];
    let mut data = [0u8; 16];
    let mut iov = IoVec {
        base: data.as_mut_ptr(),
        len: data.len(),
    };
    let mut message = MsgHdr {
        name: address.as_mut_ptr(),
        namelen: address.len().try_into().unwrap(),
        iov: &raw mut iov,
        iovlen: 1,
        control: std::ptr::null_mut(),
        controllen: 0,
        flags: 0,
    };
    // SAFETY: The message and both pointed-to buffers are valid and writable.
    assert_eq!(
        unsafe { recvmsg(receiver.as_raw_fd(), &raw mut message, 0) },
        6
    );
    assert_eq!(&data[..6], b"update");
    assert_eq!(message.namelen, 16);
    assert_eq!(u16::from_ne_bytes(address[..2].try_into().unwrap()), 2);
    assert_eq!(
        u16::from_be_bytes(address[2..4].try_into().unwrap()),
        sender.local_addr().unwrap().port()
    );
    assert_eq!(&address[4..8], &[127, 0, 0, 1]);
    println!("RECVMSG IPv4 PEER PASS");
}

fn unprivileged() {
    // SAFETY: Plain credential syscall without pointers.
    assert_eq!(unsafe { setresuid(1000, 1000, 1000) }, 0);
    expect_errno(File::open("/dev/watchdog"), EACCES, "user watchdog");
    expect_errno(File::open("/dev/hatos-bootenv"), EACCES, "user bootenv");
    expect_errno(File::open("/dev/mmcblk0p3"), EACCES, "user slot read");
    expect_errno(
        OpenOptions::new().write(true).open("/dev/mmcblk0p3"),
        EACCES,
        "user slot write",
    );
    println!("UNPRIVILEGED PASS");
}

fn main() {
    watchdog_window();
    slot_refusals();
    slot_writes();
    bootenv();
    recvmsg_reports_ipv4_sender();
    unprivileged();
    println!("UPDATE NODES PASS");
}
