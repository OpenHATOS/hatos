//! Guest verification fixture for AArch64 Rust kernel file-backed `MAP_PRIVATE` `mmap` (#47).
//!
//! Exercises multi-page private snapshots, partial-page zero padding, non-zero page offsets,
//! private write isolation, `PROT_EXEC` I-cache maintenance, `SIGBUS` on whole pages past EOF,
//! `MAP_FIXED_NOREPLACE` (`EEXIST`), atomic `MAP_FIXED` replacement, explicit backing checks
//! (`eventfd`/`epoll` -> `ENODEV`), `O_WRONLY` (`EACCES`), `off_t` `EOVERFLOW`,
//! `MAP_SHARED_VALIDATE` (`EOPNOTSUPP`), and `fork()` CoW preservation.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;

const PAGE_SIZE: usize = 4096;
const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const PROT_EXEC: i32 = 4;
const MAP_PRIVATE: i32 = 0x02;
const MAP_SHARED_VALIDATE: i32 = 0x03;
const MAP_FIXED: i32 = 0x10;
const MAP_FIXED_NOREPLACE: i32 = 0x10_0000;
const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;

const EACCES: i32 = 13;
const EEXIST: i32 = 17;
const ENODEV: i32 = 19;
const EOVERFLOW: i32 = 75;
const EOPNOTSUPP: i32 = 95;
const SIGBUS: i32 = 7;

const SYS_EVENTFD2: i64 = 19;
const SYS_EPOLL_CREATE1: i64 = 20;

unsafe extern "C" {
    fn mmap(
        addr: *mut c_void,
        length: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut c_void;
    fn mprotect(addr: *mut c_void, length: usize, prot: i32) -> i32;
    fn munmap(addr: *mut c_void, length: usize) -> i32;
    fn fork() -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn _exit(status: i32) -> !;
    fn close(fd: i32) -> i32;
    fn syscall(num: i64, ...) -> i64;
    fn __errno_location() -> *mut i32;
}

fn last_errno() -> i32 {
    // SAFETY: `__errno_location` returns a valid thread-local errno pointer.
    unsafe { *__errno_location() }
}

fn check(cond: bool, msg: &str) {
    if !cond {
        eprintln!("FILE_MMAP TEST FAIL: {msg} (errno={})", last_errno());
        // SAFETY: Immediate process exit on fixture failure.
        unsafe { _exit(1) };
    }
}

fn pattern(idx: usize) -> u8 {
    u8::try_from((idx.wrapping_mul(37).wrapping_add(13)) & 0xff).unwrap_or(0)
}

fn run_tests() {
    let _ = std::fs::create_dir_all("/tmp");
    let payload: Vec<u8> = (0..5000usize).map(pattern).collect();
    let path_a = "/tmp/mmap-a.bin";
    let path_b = "/tmp/mmap-b.bin";
    let path_exec = "/tmp/mmap-exec.bin";

    {
        let mut f = File::create(path_a).expect("create mmap-a");
        f.write_all(&payload).expect("write mmap-a");
    }
    {
        let mut f = File::create(path_b).expect("create mmap-b");
        f.write_all(&[0x5a_u8; PAGE_SIZE]).expect("write mmap-b");
    }
    {
        // AArch64: `mov w0, #42` (0x5280_0540); `ret` (0xd65f_03c0).
        let code: [u32; 2] = [0x5280_0540, 0xd65f_03c0];
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&code[0].to_le_bytes());
        bytes[4..].copy_from_slice(&code[1].to_le_bytes());
        let mut f = File::create(path_exec).expect("create mmap-exec");
        f.write_all(&bytes).expect("write mmap-exec");
    }

    let mut file_a = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path_a)
        .expect("open mmap-a rw");
    let fd_a = file_a.as_raw_fd();

    // 1. Multi-page MAP_PRIVATE mapping: 2 populated pages + 1 whole page past EOF (SIGBUS).
    // SAFETY: `fd_a` is a valid open regular file; mapping covers 3 pages.
    let mapped = unsafe {
        mmap(
            std::ptr::null_mut(),
            3 * PAGE_SIZE,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE,
            fd_a,
            0,
        )
    };
    check(mapped != MAP_FAILED, "MAP_PRIVATE 3-page map");

    // SAFETY: Pages 0 and 1 overlap the 5000-byte file; trailing bytes of page 1 are zeroed.
    let slice = unsafe { std::slice::from_raw_parts_mut(mapped.cast::<u8>(), 2 * PAGE_SIZE) };
    check(slice[..payload.len()] == payload[..], "file bytes match");
    check(
        slice[payload.len()..].iter().all(|&b| b == 0),
        "partial trailing page zero-filled",
    );

    // 2. Private write isolation: modifying mapped memory must not modify the underlying file.
    slice[0] ^= 0xff;
    slice[4096] ^= 0xff;
    let mut disk_head = [0u8; 1];
    file_a.seek(SeekFrom::Start(0)).expect("seek 0");
    file_a.read_exact(&mut disk_head).expect("read head");
    check(
        disk_head[0] == payload[0],
        "MAP_PRIVATE write isolated from file",
    );

    // 3. Whole page strictly past EOF must raise SIGBUS (signal 7) in a forked child,
    //    while populated pages remain intact across fork CoW.
    // SAFETY: Forking a single-threaded test process.
    let pid = unsafe { fork() };
    check(pid >= 0, "fork for SIGBUS check");
    if pid == 0 {
        // SAFETY: Verify child sees parent's private write, then read page 2 past EOF.
        unsafe {
            let p0 = mapped.cast::<u8>().read_volatile();
            if p0 != (payload[0] ^ 0xff) {
                _exit(2);
            }
            let _ = mapped.cast::<u8>().add(2 * PAGE_SIZE).read_volatile();
            _exit(3);
        }
    }
    let mut status = 0i32;
    // SAFETY: Valid child pid and status pointer.
    check(
        unsafe { waitpid(pid, &raw mut status, 0) } == pid,
        "waitpid SIGBUS child",
    );
    check(
        (status & 0x7f) == SIGBUS,
        "whole page past EOF raised SIGBUS",
    );

    // 4. Non-zero page-aligned offset = 4096.
    // SAFETY: Valid regular file fd and page-aligned offset.
    let off_map = unsafe {
        mmap(
            std::ptr::null_mut(),
            PAGE_SIZE,
            PROT_READ,
            MAP_PRIVATE,
            fd_a,
            4096,
        )
    };
    check(off_map != MAP_FAILED, "non-zero offset map");
    // SAFETY: Mapping covers 1 page overlapping bytes 4096..5000.
    let off_slice = unsafe { std::slice::from_raw_parts(off_map.cast::<u8>(), PAGE_SIZE) };
    let tail_len = payload.len() - PAGE_SIZE;
    check(
        off_slice[..tail_len] == payload[PAGE_SIZE..],
        "offset=4096 bytes match",
    );
    check(
        off_slice[tail_len..].iter().all(|&b| b == 0),
        "offset=4096 tail zero-filled",
    );

    // 5. MAP_FIXED_NOREPLACE over existing mapping returns EEXIST; MAP_FIXED atomically replaces it.
    let file_b = File::open(path_b).expect("open mmap-b");
    let fd_b = file_b.as_raw_fd();
    // SAFETY: Testing MAP_FIXED_NOREPLACE collision against `off_map`.
    let collide = unsafe {
        mmap(
            off_map,
            PAGE_SIZE,
            PROT_READ,
            MAP_PRIVATE | MAP_FIXED_NOREPLACE,
            fd_b,
            0,
        )
    };
    check(
        collide == MAP_FAILED && last_errno() == EEXIST,
        "MAP_FIXED_NOREPLACE returns EEXIST",
    );

    // SAFETY: Testing atomic MAP_FIXED replacement over `off_map`.
    let replaced = unsafe {
        mmap(
            off_map,
            PAGE_SIZE,
            PROT_READ,
            MAP_PRIVATE | MAP_FIXED,
            fd_b,
            0,
        )
    };
    check(replaced == off_map, "MAP_FIXED replacement succeeded");
    // SAFETY: Replaced page holds 4096 bytes of 0x5a.
    let rep_slice = unsafe { std::slice::from_raw_parts(replaced.cast::<u8>(), PAGE_SIZE) };
    check(
        rep_slice.iter().all(|&b| b == 0x5a),
        "MAP_FIXED replacement bytes match",
    );
    // SAFETY: Valid mapped regions.
    check(
        unsafe { munmap(replaced, PAGE_SIZE) } == 0,
        "munmap replaced",
    );
    check(
        unsafe { munmap(mapped, 3 * PAGE_SIZE) } == 0,
        "munmap mapped",
    );

    // 6. PROT_EXEC file mapping executes freshly mapped code (proving D-cache clean + I-cache invalidation).
    #[cfg(target_arch = "aarch64")]
    {
        let file_exec = File::open(path_exec).expect("open mmap-exec");
        // SAFETY: Mapping executable AArch64 `mov w0, #42; ret` from regular file.
        let code_map = unsafe {
            mmap(
                std::ptr::null_mut(),
                PAGE_SIZE,
                PROT_READ | PROT_EXEC,
                MAP_PRIVATE,
                file_exec.as_raw_fd(),
                0,
            )
        };
        check(code_map != MAP_FAILED, "PROT_EXEC file map");
        // SAFETY: `code_map` holds valid AArch64 `extern "C" fn() -> u32`.
        let func: extern "C" fn() -> u32 = unsafe { std::mem::transmute(code_map) };
        check(func() == 42, "PROT_EXEC mapped code returned 42");
        // SAFETY: Valid mapped region.
        check(
            unsafe { munmap(code_map, PAGE_SIZE) } == 0,
            "munmap code_map",
        );

        // Also test PROT_READ -> mprotect(PROT_READ | PROT_EXEC) on a file-backed page.
        // SAFETY: Mapping AArch64 code page non-executable first, then upgrading via mprotect.
        let ro_code = unsafe {
            mmap(
                std::ptr::null_mut(),
                PAGE_SIZE,
                PROT_READ,
                MAP_PRIVATE,
                file_exec.as_raw_fd(),
                0,
            )
        };
        check(ro_code != MAP_FAILED, "PROT_READ file map before mprotect");
        // SAFETY: Valid mapped page being upgraded to PROT_READ | PROT_EXEC.
        check(
            unsafe { mprotect(ro_code, PAGE_SIZE, PROT_READ | PROT_EXEC) } == 0,
            "mprotect PROT_READ|PROT_EXEC",
        );
        // SAFETY: `ro_code` holds valid AArch64 `extern "C" fn() -> u32`.
        let func2: extern "C" fn() -> u32 = unsafe { std::mem::transmute(ro_code) };
        check(func2() == 42, "mprotect PROT_EXEC code returned 42");
        // SAFETY: Valid mapped region.
        check(unsafe { munmap(ro_code, PAGE_SIZE) } == 0, "munmap ro_code");
    }

    // 7. Explicit backing check: eventfd and epoll fds must return ENODEV.
    // SAFETY: Linux eventfd2(0, 0) and epoll_create1(0) syscalls.
    let efd = unsafe { syscall(SYS_EVENTFD2, 0_i64, 0_i64) as i32 };
    check(efd >= 0, "eventfd2 created");
    // SAFETY: Probing mmap refusal on eventfd.
    let efd_map = unsafe {
        mmap(
            std::ptr::null_mut(),
            PAGE_SIZE,
            PROT_READ,
            MAP_PRIVATE,
            efd,
            0,
        )
    };
    check(
        efd_map == MAP_FAILED && last_errno() == ENODEV,
        "eventfd mmap returns ENODEV",
    );
    // SAFETY: Closing valid eventfd.
    unsafe { close(efd) };

    // SAFETY: Linux epoll_create1(0) syscall.
    let epfd = unsafe { syscall(SYS_EPOLL_CREATE1, 0_i64) as i32 };
    check(epfd >= 0, "epoll_create1 created");
    // SAFETY: Probing mmap refusal on epoll fd.
    let ep_map = unsafe {
        mmap(
            std::ptr::null_mut(),
            PAGE_SIZE,
            PROT_READ,
            MAP_PRIVATE,
            epfd,
            0,
        )
    };
    check(
        ep_map == MAP_FAILED && last_errno() == ENODEV,
        "epoll mmap returns ENODEV",
    );
    // SAFETY: Closing valid epoll fd.
    unsafe { close(epfd) };

    // 8. O_WRONLY fd must return EACCES.
    let wronly = OpenOptions::new()
        .write(true)
        .open(path_a)
        .expect("open O_WRONLY");
    // SAFETY: Probing mmap refusal on write-only regular file fd.
    let wo_map = unsafe {
        mmap(
            std::ptr::null_mut(),
            PAGE_SIZE,
            PROT_READ,
            MAP_PRIVATE,
            wronly.as_raw_fd(),
            0,
        )
    };
    check(
        wo_map == MAP_FAILED && last_errno() == EACCES,
        "O_WRONLY mmap returns EACCES",
    );

    // 9. Rounded offset span overflowing off_t must return EOVERFLOW.
    let near_max = i64::MAX & !(PAGE_SIZE as i64 - 1);
    // SAFETY: Probing off_t overflow validation.
    let ovf_map = unsafe {
        mmap(
            std::ptr::null_mut(),
            2 * PAGE_SIZE,
            PROT_READ,
            MAP_PRIVATE,
            fd_a,
            near_max,
        )
    };
    check(
        ovf_map == MAP_FAILED && last_errno() == EOVERFLOW,
        "off_t overflow returns EOVERFLOW",
    );

    // 10. MAP_SHARED_VALIDATE with unknown flag bit must return EOPNOTSUPP.
    // SAFETY: Probing MAP_SHARED_VALIDATE unknown flag rejection.
    let bad_sv = unsafe {
        mmap(
            std::ptr::null_mut(),
            PAGE_SIZE,
            PROT_READ,
            MAP_SHARED_VALIDATE | (1 << 30),
            fd_a,
            0,
        )
    };
    check(
        bad_sv == MAP_FAILED && last_errno() == EOPNOTSUPP,
        "MAP_SHARED_VALIDATE unknown flag returns EOPNOTSUPP",
    );

    // 11. Mapping survives close(fd), unlink, and creating a replacement file at the same path.
    let path_ephemeral = "/tmp/mmap-ephemeral.bin";
    {
        let mut f = File::create(path_ephemeral).expect("create mmap-ephemeral");
        f.write_all(&[0xa7_u8; 1024]).expect("write mmap-ephemeral");
    }
    let eph_map = {
        let f = File::open(path_ephemeral).expect("open mmap-ephemeral");
        // SAFETY: Valid regular file fd.
        unsafe {
            mmap(
                std::ptr::null_mut(),
                PAGE_SIZE,
                PROT_READ,
                MAP_PRIVATE,
                f.as_raw_fd(),
                0,
            )
        }
    };
    check(eph_map != MAP_FAILED, "ephemeral MAP_PRIVATE map");
    std::fs::remove_file(path_ephemeral).expect("unlink mmap-ephemeral");
    {
        let mut f = File::create(path_ephemeral).expect("recreate mmap-ephemeral");
        f.write_all(&[0x33_u8; 1024]).expect("write replacement");
    }
    // SAFETY: Mapping retains original 0xa7 snapshot after close + unlink + recreate.
    let eph_slice = unsafe { std::slice::from_raw_parts(eph_map.cast::<u8>(), PAGE_SIZE) };
    check(
        eph_slice[..1024].iter().all(|&b| b == 0xa7) && eph_slice[1024..].iter().all(|&b| b == 0),
        "mapping survives close+unlink+recreate",
    );
    // SAFETY: Valid mapped region.
    check(unsafe { munmap(eph_map, PAGE_SIZE) } == 0, "munmap eph_map");

    println!("FILE_MMAP TEST PASS");
}

fn main() {
    // Run inside a forked child when executed as PID 1 so SIGBUS / waitpid work cleanly.
    // SAFETY: Standard fork/waitpid.
    unsafe {
        let child = fork();
        if child == 0 {
            run_tests();
            _exit(0);
        }
        if child < 0 {
            eprintln!("FILE_MMAP TEST FAIL: top-level fork failed");
            _exit(1);
        }
        let mut status = 0i32;
        if waitpid(child, &raw mut status, 0) != child || status != 0 {
            eprintln!("FILE_MMAP TEST FAIL: worker status={status:#x}");
            _exit(1);
        }
    }
}
