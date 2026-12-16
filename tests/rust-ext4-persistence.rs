//! Disposable guest fixture for writes and namespace operations on persistent SD data.

use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::Path,
    process::Command,
};

const DIRECTORIES: [&str; 4] = ["/home", "/var", "/usr/local", "/etc/local"];
const PROOF: &str = ".hatos-persistence";

unsafe extern "C" {
    fn umask(mode: u32) -> u32;
    fn swapon(path: *const std::ffi::c_char, flags: i32) -> i32;
    fn swapoff(path: *const std::ffi::c_char) -> i32;
    fn setresuid(real: u32, effective: u32, saved: u32) -> i32;
    fn setresgid(real: u32, effective: u32, saved: u32) -> i32;
}

fn check_swap() -> std::io::Result<()> {
    let active = || fs::read_to_string("/proc/swaps");
    let partition = c"/dev/mmcblk0p3";
    let listing = active()?;
    assert!(listing.lines().any(|line| line.split_whitespace().eq([
        "/dev/mmcblk0p3",
        "partition",
        "1048572",
        "0",
        "-2"
    ])));
    // SAFETY: The fixture uses these fixed device paths on its own disposable card.
    unsafe {
        assert_eq!(swapoff(partition.as_ptr()), 0);
        assert_eq!(active()?.lines().count(), 1);
        assert_eq!(swapon(c"/dev/mmcblk0p2".as_ptr(), 0), -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(16));
        assert_eq!(swapon(partition.as_ptr(), 0), 0);
        assert_eq!(swapon(partition.as_ptr(), 0), -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(16));
    }
    assert!(active()?.contains("/dev/mmcblk0p3"));
    Ok(())
}

fn write_each() -> std::io::Result<()> {
    check_swap()?;
    assert_eq!(fs::create_dir("/etc").unwrap_err().raw_os_error(), Some(17));
    assert_eq!(
        fs::create_dir("/etc/readonly-check")
            .unwrap_err()
            .raw_os_error(),
        Some(30)
    );
    // SAFETY: This fixture runs as a separate process in a disposable guest.
    unsafe { umask(0o027) };
    for base in DIRECTORIES {
        let dir = Path::new(base).join(PROOF);
        fs::create_dir(&dir)?;
        assert_eq!(fs::metadata(&dir)?.mode() & 0o777, 0o750);
        let payload = dir.join("payload");
        let first = dir.join("new");
        let mut file = File::create(&first)?;
        file.write_all(base.as_bytes())?;
        file.seek(SeekFrom::Start(8192))?;
        file.write_all(b"tail to truncate")?;
        file.set_len(8196)?;
        file.sync_data()?;
        assert_eq!(
            File::open(&first)?.set_len(0).unwrap_err().raw_os_error(),
            Some(9)
        );
        let mut victim = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&payload)?;
        victim.write_all(b"old target")?;
        fs::rename(&first, &payload)?;
        assert_eq!(victim.metadata()?.nlink(), 0);
        victim.seek(SeekFrom::Start(0))?;
        let mut old = String::new();
        victim.read_to_string(&mut old)?;
        assert_eq!(old, "old target");
        drop(victim);
        fs::set_permissions(&payload, fs::Permissions::from_mode(0o640))?;
        symlink("payload", dir.join("link"))?;
        let scratch = dir.join("scratch");
        fs::create_dir(&scratch)?;
        fs::remove_dir(&scratch)?;
        File::open(&dir)?.sync_all()?;
    }
    let sticky = Path::new("/home").join(PROOF).join("sticky");
    // The group remains unable to modify payloads, but can search for the
    // sticky directory exercise.
    fs::set_permissions(sticky.parent().unwrap(), fs::Permissions::from_mode(0o755))?;
    fs::create_dir(&sticky)?;
    File::create(sticky.join("root-owned"))?.sync_all()?;
    fs::set_permissions(&sticky, fs::Permissions::from_mode(0o1777))?;
    assert!(
        Command::new("/bin/ext4-persist-check")
            .arg("denied")
            .status()?
            .success()
    );
    File::open(&sticky)?.sync_all()?;
    verify_each()
}

fn verify_dac() -> std::io::Result<()> {
    // SAFETY: This dedicated child permanently drops its root UID and GID.
    assert_eq!(unsafe { setresgid(1000, 1000, 1000) }, 0);
    // SAFETY: All three UID values are ordinary unprivileged numeric IDs.
    assert_eq!(unsafe { setresuid(1000, 1000, 1000) }, 0);
    // SAFETY: This unprivileged process submits the active partition's static path.
    assert_eq!(unsafe { swapoff(c"/dev/mmcblk0p3".as_ptr()) }, -1);
    assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(1));
    let dir = Path::new("/home").join(PROOF);
    assert_eq!(
        File::create(dir.join("denied")).unwrap_err().raw_os_error(),
        Some(13)
    );
    let sticky = dir.join("sticky");
    let root = sticky.join("root-owned");
    let own = sticky.join("owned");
    let file = File::create(&own)?;
    assert_eq!(file.metadata()?.uid(), 1000);
    assert_eq!(file.metadata()?.gid(), 1000);
    assert_eq!(fs::remove_file(&root).unwrap_err().raw_os_error(), Some(1));
    assert_eq!(fs::rename(&own, &root).unwrap_err().raw_os_error(), Some(1));
    fs::remove_file(&own)
}

fn verify_each() -> std::io::Result<()> {
    for base in DIRECTORIES {
        let dir = Path::new(base).join(PROOF);
        let payload = dir.join("payload");
        let data = fs::read(dir.join("link"))?;
        assert_eq!(&data[..base.len()], base.as_bytes());
        assert_eq!(&data[8192..], b"tail");
        assert!(data[base.len()..8192].iter().all(|&byte| byte == 0));
        let info = fs::metadata(&payload)?;
        assert_eq!(info.mode() & 0o777, 0o640);
        assert_eq!(info.dev(), (179 << 8) | 4);
        assert_eq!(info.len(), 8196);
        assert!(!dir.join("new").exists());
        assert!(!dir.join("scratch").exists());
    }
    Ok(())
}

fn check_clock() -> std::io::Result<()> {
    let saved = fs::read_to_string("/data/var/lib/hatos/clock-unix")?;
    let floor: u64 = saved.trim_end().parse().unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    println!("OFFLINE CLOCK saved={floor} now={now}");
    assert!((1_800_000_000..1_800_000_600).contains(&floor));
    assert!((floor..floor + 600).contains(&now));
    Ok(())
}

fn main() -> std::io::Result<()> {
    assert!(
        fs::read_to_string("/proc/cmdline")?
            .split_whitespace()
            .any(|arg| arg == "hatos.disposable_vm=1")
    );
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("write") => {
            check_clock()?;
            write_each()?;
            println!("RUST EXT4 FOUR PERSISTENT PATHS WRITTEN");
        }
        Some("verify") => {
            let generation = args.next().expect("expected the rebuilt root generation");
            assert_eq!(
                fs::read_to_string("/etc/generation")?.trim_end(),
                generation
            );
            check_clock()?;
            verify_each()?;
            println!("RUST EXT4 FOUR PERSISTENT PATHS VERIFIED");
        }
        Some("denied") => verify_dac()?,
        Some("swap-pressure") => swap_pressure()?,
        _ => panic!("expected write or verify"),
    }
    Ok(())
}

fn swap_used() -> std::io::Result<usize> {
    let text = fs::read_to_string("/proc/swaps")?;
    let line = text
        .lines()
        .find(|line| line.starts_with("/dev/mmcblk0p3	"))
        .expect("SD swap is active");
    Ok(line.split_whitespace().nth(3).unwrap().parse().unwrap())
}

fn swap_pressure() -> std::io::Result<()> {
    use std::ffi::c_void;
    use std::ptr;

    const PAGE: usize = 4096;
    const MIB: usize = 1024 * 1024;
    const PROT_READ_WRITE: i32 = 3;
    const PRIVATE_ANONYMOUS: i32 = 0x22;

    unsafe extern "C" {
        fn mmap(
            addr: *mut c_void,
            length: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: i64,
        ) -> *mut c_void;
        fn munmap(addr: *mut c_void, length: usize) -> i32;
        fn mremap(old: *mut c_void, old_len: usize, new_len: usize, flags: i32, ...)
        -> *mut c_void;
        fn fork() -> i32;
        fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
        fn _exit(status: i32) -> !;
    }

    let text = fs::read_to_string("/proc/meminfo")?;
    let free_kib: usize = text
        .lines()
        .find_map(|line| line.strip_prefix("MemFree:"))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let size = free_kib.checked_mul(1024).unwrap().next_multiple_of(PAGE) + 12 * MIB;
    let pattern =
        |index: usize| (index as u64).wrapping_mul(0xb2d8_57a2_624a_db1f) ^ 0xc3bc_bc07_8adf_10a5;
    println!("RUST SWAP PRESSURE test_bytes={size}");

    // SAFETY: This disposable fixture owns both private anonymous mappings.
    // All aligned volatile reads and writes stay inside the active mapping.
    unsafe {
        let failed = usize::MAX as *mut c_void;
        let original = mmap(
            ptr::null_mut(),
            size,
            PROT_READ_WRITE,
            PRIVATE_ANONYMOUS,
            -1,
            0,
        );
        assert_ne!(original, failed);
        let pages = size / PAGE;
        for index in 0..pages {
            original
                .cast::<u8>()
                .add(index * PAGE)
                .cast::<u64>()
                .write_volatile(pattern(index));
        }
        let used = swap_used()?;
        assert!(
            used >= 12 * 1024,
            "pressure must use swap, found {used} KiB"
        );
        println!("RUST SWAP PAGE-OUT used_kib={used}");

        let destination = mmap(ptr::null_mut(), size, 0, PRIVATE_ANONYMOUS, -1, 0);
        assert_ne!(destination, failed);
        assert_ne!(destination, original);
        const MREMAP_MAYMOVE_FIXED: i32 = 3;
        assert_eq!(
            mremap(original, size, size, MREMAP_MAYMOVE_FIXED, destination),
            destination
        );

        // Read backwards so pages reclaimed during verification are likely
        // already checked. This keeps the test from simulating a full RAM thrash.
        for index in (0..pages).rev() {
            let value = destination.cast::<u8>().add(index * PAGE).cast::<u64>();
            assert_eq!(value.read_volatile(), pattern(index), "page {index}");
        }
        println!("RUST SWAP REMAP VERIFIED");
        assert_eq!(swapoff(c"/dev/mmcblk0p3".as_ptr()), -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(12));

        // Keep the low address window, which contains pages from the start
        // of the reclaim scan, and release the remaining pressure before fork.
        let window = 32 * MIB;
        assert_eq!(
            munmap(destination.cast::<u8>().add(window).cast(), size - window),
            0
        );
        let used = swap_used()?;
        assert!(
            used > 1024,
            "expected a swapped fork window, found {used} KiB"
        );
        let child = fork();
        assert!(child >= 0);
        if child == 0 {
            for index in 0..(window / PAGE) {
                let value = destination.cast::<u8>().add(index * PAGE).cast::<u64>();
                if value.read_volatile() != pattern(index) {
                    _exit(1);
                }
                value.write_volatile(!pattern(index));
            }
            _exit(0);
        }
        let mut status = -1;
        assert_eq!(waitpid(child, &raw mut status, 0), child);
        assert_eq!(status, 0);
        println!("RUST SWAP CHILD VERIFIED");

        // Page in the surviving parent's data with swapoff, which now has
        // enough free RAM. The child's modifications must not show up here.
        let remaining = swap_used()?;
        assert!(remaining > 0, "expected live slots before swapoff");
        println!("RUST SWAP BEFORE DRAIN used_kib={remaining}");
        assert_eq!(swapoff(c"/dev/mmcblk0p3".as_ptr()), 0);
        assert_eq!(fs::read_to_string("/proc/swaps")?.lines().count(), 1);
        for index in 0..(window / PAGE) {
            let value = destination.cast::<u8>().add(index * PAGE).cast::<u64>();
            assert_eq!(value.read_volatile(), pattern(index), "parent page {index}");
        }
        assert_eq!(munmap(destination, window), 0);
        assert_eq!(swapon(c"/dev/mmcblk0p3".as_ptr(), 0), 0);
    }
    println!("RUST SWAP PAGE DATA VERIFIED");
    Ok(())
}
