//! Minimal static musl program for the x86-64 UEFI kernel smoke.
#![no_std]
#![no_main]

use core::{
    panic::PanicInfo,
    ptr,
    sync::atomic::{AtomicI32, Ordering},
};

#[cfg(hatos_net)]
#[path = "x86-uefi-net.rs"]
mod net;

#[path = "../config/cosmic-vm/smp.rs"]
mod smp;

#[link(name = "c")]
unsafe extern "C" {
    fn mount(
        source: *const core::ffi::c_char,
        target: *const core::ffi::c_char,
        kind: *const core::ffi::c_char,
        flags: usize,
        data: *const u8,
    ) -> i32;
    fn open(path: *const core::ffi::c_char, flags: i32, ...) -> i32;
    fn read(fd: i32, data: *mut u8, length: usize) -> isize;
    fn ioctl(fd: i32, request: i32, ...) -> i32;
    fn __errno_location() -> *mut core::ffi::c_int;
    fn syscall(number: i64, ...) -> i64;
    fn clone(
        entry: extern "C" fn(*mut u8) -> i32,
        stack: *mut u8,
        flags: i32,
        argument: *mut u8,
        ...
    ) -> i32;
    fn pthread_create(
        thread: *mut usize,
        attributes: *const u8,
        entry: extern "C" fn(*mut u8) -> *mut u8,
        data: *mut u8,
    ) -> i32;
    fn pthread_join(thread: usize, value: *mut *mut u8) -> i32;
    fn close(fd: i32) -> i32;
    fn mkdir(path: *const core::ffi::c_char, mode: u32) -> i32;
    fn getpid() -> i32;
    fn getauxval(kind: usize) -> usize;
    fn setegid(gid: u32) -> i32;
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
    fn write(fd: i32, data: *const u8, length: usize) -> isize;
    fn unlink(path: *const core::ffi::c_char) -> i32;
}

/// Reports the step that failed through the exit code and reports false.
fn fail(code: i32) -> bool {
    // The caller maps a false result to a fixed exit code; keep the detail.
    REPORTED.store(code, Ordering::Relaxed);
    false
}

static REPORTED: AtomicI32 = AtomicI32::new(0);

/// Writes through the NVMe data volume, commits and flushes the journal, reads
/// the file back and removes it.
fn test_nvme_data() -> bool {
    const O_RDWR: i32 = 2;
    const O_CREAT: i32 = 0o100;
    const O_TRUNC: i32 = 0o1000;
    let payload = b"hatos-nvme-data";
    // SAFETY: The paths are static C strings and the buffer is live.
    unsafe {
        // Linux x86-64 stat begins with st_dev and st_ino.
        let mut data = [0_u64; 18];
        let mut home = [0_u64; 18];
        if syscall(4, c"/data/home".as_ptr(), data.as_mut_ptr()) != 0
            || syscall(4, c"/home".as_ptr(), home.as_mut_ptr()) != 0
            || data[..2] != home[..2]
        {
            return fail(66);
        }
        let path = c"/data/nvme-check".as_ptr();
        let fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0o644);
        if fd < 0 {
            return fail(60);
        }
        if write(fd, payload.as_ptr(), payload.len()) != payload.len() as isize {
            return fail(61);
        }
        // fsync commits the journal and flushes the block device.
        if syscall(74, fd) != 0 || close(fd) != 0 {
            return fail(62);
        }
        let fd = open(path, 0);
        if fd < 0 {
            return fail(63);
        }
        if syscall(5, fd, data.as_mut_ptr()) != 0 || data[0] != home[0] {
            return fail(67);
        }
        let mut read_back = [0_u8; 15];
        let length = read(fd, read_back.as_mut_ptr(), read_back.len());
        if close(fd) != 0 || length != payload.len() as isize || &read_back != payload {
            return fail(64);
        }
        if unlink(path) != 0 {
            return fail(65);
        }
        true
    }
}

/// Resets the disposition of every catchable signal, the sequence the Rust
/// runtime performs at startup (SIGSEGV through `uucore`, SIGQUIT in shells).
fn test_sigaction() -> bool {
    let action = [0_u64; 4]; // SIG_DFL, no flags, empty mask.
    let mut old = [0_u64; 4];
    for signal in (1_i64..=64).filter(|signal| !matches!(*signal, 9 | 19)) {
        // SAFETY: The buffers are live and sigsetsize is 8 as Linux x86-64
        // requires; each call writes only the queried disposition.
        if unsafe {
            syscall(
                13,
                signal,
                action.as_ptr() as u64,
                old.as_mut_ptr() as u64,
                8_u64,
            )
        } != 0
        {
            return false;
        }
    }
    true
}

fn test_pcm() -> bool {
    let mut tone = [0_u8; 4096];
    for (index, frame) in tone.chunks_exact_mut(4).enumerate() {
        let sample = if index % 64 < 32 { 4096_i16 } else { -4096_i16 };
        frame[..2].copy_from_slice(&sample.to_le_bytes());
        frame[2..].copy_from_slice(&sample.to_le_bytes());
    }
    // SAFETY: The paths and buffers are live. Use an unprivileged effective
    // UID while retaining the saved root UID for the rest of the fixture.
    unsafe {
        if syscall(117, -1_i32, 1000_i32, -1_i32) != 0 {
            return false;
        }
        let path = c"/dev/hatos-pcm";
        let fd = open(path.as_ptr(), 1);
        if fd < 0 || open(path.as_ptr(), 1) != -1 || *__errno_location() != 16 || close(fd) != 0 {
            return false;
        }
        let fd = open(path.as_ptr(), 1);
        if fd < 0 {
            return false;
        }
        // Stop making syscalls for longer than a DMA ring. The timer must
        // stop playback and deliver the alarm. Split the next stereo frame
        // across the idle reset so a lost half-frame is audible in the WAV.
        if cfg!(hatos_hda) {
            unsafe extern "C" {
                fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
            }
            if (0..4).any(|_| write(fd, tone.as_ptr(), tone.len()) != tone.len() as isize)
                || write(fd, tone.as_ptr(), 2) != 2
                || signal(14, record_alarm) == usize::MAX
                || syscall(37, 2_u32) != 0
            {
                return false;
            }
            while ALARM_DELIVERED.load(Ordering::Relaxed) != 14 {
                core::hint::spin_loop();
            }
        }
        // Exercise ring wrap on HDA and leave a long enough tone for the bench mic.
        let periods = if cfg!(hatos_hda) { 96 } else { 8 };
        for period in 0..periods {
            let mut offset = if cfg!(hatos_hda) && period == 0 { 2 } else { 0 };
            while offset < tone.len() {
                let remaining = (tone.len() - offset).min(if cfg!(hatos_hda) { 1535 } else { 1536 });
                let Ok(written) = usize::try_from(write(fd, tone.as_ptr().add(offset), remaining))
                else {
                    return false;
                };
                if written == 0 || written > remaining {
                    return false;
                }
                offset += written;
            }
        }
        close(fd) == 0 && syscall(117, -1_i32, 0_i32, -1_i32) == 0
    }
}

static EXEC_BSS: AtomicI32 = AtomicI32::new(0);

#[unsafe(no_mangle)]
extern "C" fn main(
    argc: i32,
    argv: *const *const core::ffi::c_char,
    env: *const *const core::ffi::c_char,
) -> i32 {
    if argc == 2 {
        // SAFETY: The CRT receives NUL-terminated strings from the process stack.
        return unsafe {
            let mode = core::ffi::CStr::from_ptr(*argv.add(1));
            if mode == c"sgid-allowed" || mode == c"sgid-restricted" {
                let restricted = mode == c"sgid-restricted";
                let group = if restricted { 1001 } else { 42 };
                return i32::from(
                    getauxval(11) != 1001
                        || getauxval(12) != 1001
                        || getauxval(13) != 1001
                        || getauxval(14) != group
                        || getauxval(23) != usize::from(!restricted)
                        || syscall(104) != 1001
                        || syscall(108) != i64::try_from(group).unwrap(),
                );
            }
            if mode == c"auxv-regular" || mode == c"auxv-secure" {
                return i32::from(
                    !verify_exec_auxv(mode == c"auxv-secure")
                        || syscall(157, 39_i32, 0_u64, 0_u64, 0_u64, 0_u64) != 1,
                );
            }
            if getpid() > 1
                && EXEC_BSS.load(Ordering::Relaxed) == 0
                && core::ffi::CStr::from_ptr(*argv.add(1)) == c"child-mode"
                && core::ffi::CStr::from_ptr(*env) == c"HATOS_EXEC=1"
                && syscall(24) == 0
                && read(43, [0_u8; 1].as_mut_ptr(), 1) == 1
                && close(43) == 0
                && test_grandchild()
                && syscall(72, 42_i32, 1_u64) == -1
                && *__errno_location() == 9
            {
                43
            } else {
                2
            }
        };
    }
    // SAFETY: No address hint is supplied. The mapping has no shared file and
    // is readable and writable for one page on success.
    let page = unsafe { mmap(ptr::null_mut(), 4096, 3, 0x22, -1, 0) };
    if page.addr() == usize::MAX {
        return 1;
    }
    // SAFETY: mmap succeeded and we access only the first byte of its page.
    if unsafe { page.read_volatile() } != 0 {
        return 2;
    }
    unsafe { page.write_volatile(91) };
    if unsafe { page.read_volatile() } != 91 || unsafe { getpid() } != 1 {
        return 3;
    }
    // SAFETY: All names are NUL-terminated static C strings. The fixture
    // attaches procfs to the empty directory supplied by its initramfs.
    if unsafe { open(c"/proc/cmdline".as_ptr(), 0) } >= 0
        || unsafe {
            mount(
                c"proc".as_ptr(),
                c"/proc".as_ptr(),
                c"proc".as_ptr(),
                0,
                ptr::null(),
            )
        } != 0
    {
        return 4;
    }
    if !test_process_root() {
        return 59;
    }
    let mut cmdline = [0; 256];
    // SAFETY: fd is checked before the read and cmdline can receive the full input.
    let fd = unsafe { open(c"/proc/cmdline".as_ptr(), 0) };
    if fd < 0 {
        return 5;
    }
    let length = unsafe { read(fd, cmdline.as_mut_ptr(), cmdline.len()) };
    let command = usize::try_from(length)
        .ok()
        .and_then(|len| cmdline.get(..len));
    if !command.is_some_and(|line| {
        let mut flags = line.split(u8::is_ascii_whitespace).filter(|arg| !arg.is_empty());
        flags.next() == Some(b"hatos.target=console.target")
            && flags.all(|arg| matches!(arg, b"hatos.virtio-gpu-probe=1" | b"hatos.virtio-block-probe=1"
                | b"hatos.virtio-sound-probe=1" | b"hatos.pcm-fixture=1" | b"hatos.nvme-data=1"
                | b"hatos.firmware-display=1" | b"hatos.gop-timing=1") || arg.starts_with(b"hatos.display-mode="))
    }) || unsafe { close(fd) } != 0
    {
        return 6;
    }
    if !test_sigaction() {
        return 7;
    }
    if command.is_some_and(|line| {
        line.split(u8::is_ascii_whitespace)
            .any(|arg| arg == b"hatos.nvme-data=1")
    }) && (!test_nvme_data() || !test_build_files(c"/data"))
    {
        return REPORTED.load(Ordering::Relaxed).max(60);
    }
    // SAFETY: Mount and mkdir arguments are static C strings.
    unsafe {
        for (kind, path) in [(c"sysfs", c"/sys"), (c"devtmpfs", c"/dev")] {
            if mount(kind.as_ptr(), path.as_ptr(), kind.as_ptr(), 0, ptr::null()) != 0 {
                return 7;
            }
        }
        if mkdir(c"/sys/test".as_ptr(), 0o755) == 0 || mkdir(c"/dev/pts".as_ptr(), 0o755) != 0 {
            return 8;
        }
        if mount(
            c"tmpfs".as_ptr(),
            c"/run".as_ptr(),
            c"tmpfs".as_ptr(),
            0,
            c"mode=invalid".as_ptr().cast(),
        ) == 0
            || mount(
                c"tmpfs".as_ptr(),
                c"/run".as_ptr(),
                c"tmpfs".as_ptr(),
                0,
                c"size=64m,mode=0755".as_ptr().cast(),
            ) != 0
            || mkdir(c"/run/test".as_ptr(), 0o755) != 0
            || mkdir(c"/run/test".as_ptr(), 0o755) == 0
        {
            return 9;
        }
    }
    if command.is_some_and(|line| line.ends_with(b" hatos.pcm-fixture=1\n")) {
        if !test_pcm() {
            return 89;
        }
        let marker = b"HATOS PCM userspace: PASS\n";
        // SAFETY: The static marker is readable for its complete length.
        unsafe { write(1, marker.as_ptr(), marker.len()) };
    }
    // A bench HTTP request also witnesses successful PCM writes if the
    // display goes dark. It does not prove audio reached the speakers.
    #[cfg(hatos_net)]
    {
        let result = net::run();
        if result != 0 {
            return result;
        }
    }
    if cfg!(hatos_hda) {
        // Preserve the playback diagnostics instead of drawing over them.
        return 0;
    }
    if !test_metadata() || !test_statfs() {
        return 11;
    }
    if !test_pty() || !test_user_pty() {
        return 10;
    }
    if !test_datagram() || !test_datagram_pair(2) || !test_datagram_pair(5) || !test_blocking_datagram() || !test_socket_shutdown() || !test_proc_exe() || !test_uname() {
        return 12;
    }
    if !test_directory() || !test_remove_directory() || !test_record_locks() {
        return 13;
    }
    if !test_clock() {
        return 14;
    }
    // SAFETY: PID 1 has no children, so neither optional output is written.
    if unsafe {
        syscall(61, -1_i64, 0_u64, 1_u64, 0_u64) != -1
            || *__errno_location() != 10
            || syscall(61, -1_i64, 0_u64, 4_u64, 0_u64) != -1
            || *__errno_location() != 22
    } {
        return 15;
    }
    if !test_stream_pair() {
        return 16;
    }
    if !test_unlink() {
        return 17;
    }
    if !test_sleep() || !test_sleep_schedules_child() {
        return 18;
    }
    if !test_build_files(c"/run") {
        return REPORTED.load(Ordering::Relaxed);
    }
    if !test_file_write() {
        return 19;
    }
    if !test_pipe() {
        return 20;
    }
    if !test_descriptor_duplication() {
        return 21;
    }
    if !test_vfork() {
        return 22;
    }
    if !test_exec() {
        return 23;
    }
    if !test_console_devices() || !test_virtual_console() {
        return 24;
    }
    if !test_heap_and_writev() {
        return 25;
    }
    if !test_poll_and_signals() {
        return 26;
    }
    if !test_signalfd() {
        return 91;
    }
    if !test_framebuffer() {
        return 27;
    }
    if !test_drm(command.is_some_and(|line| {
        line.split(u8::is_ascii_whitespace)
            .any(|arg| arg == b"hatos.virtio-gpu-probe=1")
    })) {
        return 43;
    }
    if !test_unix_listener() || !test_abstract_unix_listener() {
        return 28;
    }
    if !test_epoll()
        || !test_nested_epoll_edges()
        || !test_pipe_epollet_backpressure()
        || !test_notifications()
        || !test_inotify()
        || !test_uevent_monitor()
    {
        return 29;
    }
    if !test_random() || !test_threads() || !test_thread_credentials() || !test_futex_requeue(131)
        || !test_futex_requeue(132) || !test_spawn_with_threads() {
        return 30;
    }
    if !test_parallel_threads() {
        return 99;
    }
    if !test_serial_nonblocking() {
        return 93;
    }
    if !test_exec_group(false) || !test_exec_group(true) {
        return 92;
    }
    if !test_exec_auxv(false) || !test_exec_auxv(true) {
        return 58;
    }
    if !test_clock_polling_yields() {
        return 57;
    }
    if !test_private_file_mapping() {
        return 47;
    }
    if !test_mremap_madvise() {
        return 60;
    }
    if !test_memfd() {
        return 48;
    }
    const LARGE_MAP: usize = 20 * 1024 * 1024;
    // SAFETY: The length is page-aligned and no file or address hint is supplied.
    let large = unsafe { mmap(ptr::null_mut(), LARGE_MAP, 3, 0x20022, -1, 0) };
    if large.addr() == usize::MAX {
        return 31;
    }
    // SAFETY: The successful mapping covers the first and last bytes.
    unsafe {
        let end = large.add(LARGE_MAP - 1);
        if large.read_volatile() != 0 || end.read_volatile() != 0 {
            return 32;
        }
        end.write_volatile(42);
        if end.read_volatile() != 42 {
            return 33;
        }
    }
    if !test_recvmsg_edge() || !test_send_credentials() || !test_socket_messages() || !test_fd_limits() || !test_blocking_pipe() {
        return 34;
    }
    if !test_positioned_file_io() || !test_renameat() || !test_sigbus_disposition() {
        return 35;
    }
    if !test_keyboard_device() {
        return 36;
    }
    if !test_pointer_device() {
        return 37;
    }
    if !test_credentials() { return 38; }
    if !test_account_switch() { return 101; }
    if !test_parent_death() { return 102; }
    if !test_alarm_handler() { return 103; }
    if !test_child_handler() { return 104; }
    if !test_control_handler() { return 105; }
    if !test_abort_signal() { return 106; }
    if !test_alternate_signal_stack() {
        return 90;
    }
    let message =
        b"HATOS x86 musl CRT, PID, mmap, mounts, metadata, PTY, datagram, directory, clock, wait4, stream pairs, unlink, sleep, file writes, pipes, dup2, vfork, exec, brk, writev, poll, signals, fbdev, Unix listen, epoll, random, child ownership, large maps, peer credentials, SCM_RIGHTS, positioned I/O, keyboard and pointer: PASS\n";
    // SAFETY: The static buffer is readable for exactly message.len() bytes.
    if unsafe { write(1, message.as_ptr(), message.len()) } == message.len() as isize {
        0
    } else {
        4
    }
}

fn test_record_locks() -> bool {
    let mut lock = [0_u8; 32];
    lock[0..2].copy_from_slice(&1_i16.to_le_bytes());
    lock[8..16].copy_from_slice(&32_i64.to_le_bytes());
    lock[16..24].copy_from_slice(&8_i64.to_le_bytes());
    // SAFETY: flock is a complete 32-byte x86-64 ABI buffer. The child
    // terminates through exit_group and wait4 receives writable status.
    unsafe {
        let fd = open(c"/run/record-lock".as_ptr(), 0x42, 0o600_i32);
        if fd < 0 || syscall(72, fd, 6_i32, lock.as_ptr()) != 0 {
            return false;
        }
        for expect_conflict in [true, false] {
            let child = syscall(57);
            if child == 0 {
                let query = syscall(72, fd, 5_i32, lock.as_mut_ptr());
                let found = i16::from_le_bytes([lock[0], lock[1]]);
                lock[0..2].copy_from_slice(&1_i16.to_le_bytes());
                let set = syscall(72, fd, 6_i32, lock.as_ptr());
                let passed = query == 0 && if expect_conflict {
                    found == 1 && set == -1 && *__errno_location() == 11
                } else {
                    found == 2 && set == 0
                };
                syscall(231, i32::from(!passed));
                return false;
            }
            let mut status = -1_i32;
            if child < 0 || syscall(61, child, &raw mut status, 0_i32, 0_u64) != child || status != 0 {
                return false;
            }
            if expect_conflict {
                let second = open(c"/run/record-lock".as_ptr(), 0);
                if second < 0 || close(second) != 0 {
                    return false;
                }
            }
        }
        close(fd) == 0
    }
}

fn test_remove_directory() -> bool {
    // SAFETY: All paths are NUL-terminated; unlinkat uses AT_FDCWD.
    unsafe {
        mkdir(c"/run/prune".as_ptr(), 0o755) == 0
            && mkdir(c"/run/prune/child".as_ptr(), 0o755) == 0
            && syscall(84, c"/run/prune".as_ptr()) == -1
            && *__errno_location() == 39
            && syscall(263, -100_i32, c"/run/prune/child".as_ptr(), 0x400_i32) == -1
            && *__errno_location() == 22
            && syscall(263, -100_i32, c"/run/prune/child/".as_ptr(), 0x200_i32) == 0
            && syscall(84, c"/run/prune".as_ptr()) == 0
    }
}

fn test_statfs() -> bool {
    let mut path_stats = [0_u64; 15];
    let mut fd_stats = [0_u64; 15];
    // SAFETY: Paths are NUL-terminated. The two arrays match the 120-byte
    // Linux x86-64 statfs layout. Null is passed only to check EFAULT.
    unsafe {
        let fd = open(c"/run".as_ptr(), 0);
        if fd < 0 {
            return false;
        }
        let path_result = syscall(137, c"/run/test".as_ptr(), path_stats.as_mut_ptr());
        let fd_result = syscall(138, fd, fd_stats.as_mut_ptr());
        let closed = close(fd);
        path_result == 0
            && fd_result == 0
            && closed == 0
            && path_stats == fd_stats
            && path_stats[1] == 4096
            && path_stats[2] == 64 * 1024 * 1024 / 4096
            && path_stats[4] > 0
            && syscall(137, c"/run/missing".as_ptr(), path_stats.as_mut_ptr()) == -1
            && *__errno_location() == 2
            && syscall(137, c"/run".as_ptr(), ptr::null_mut::<u8>()) == -1
            && *__errno_location() == 14
            && syscall(138, -1_i32, fd_stats.as_mut_ptr()) == -1
            && *__errno_location() == 9
    }
}

fn test_metadata() -> bool {
    let mut bytes = [0xff_u8; 144];
    let output = bytes.as_mut_ptr();
    let mode = |bytes: &[u8; 144]| u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
    // SAFETY: The paths are terminated, and each syscall can write exactly
    // 144 bytes to the allocated buffer.
    unsafe {
        let mut root = [0_u64; 18];
        let mut run = [0_u64; 18];
        if syscall(4, c"/".as_ptr(), root.as_mut_ptr()) != 0
            || syscall(4, c"/run".as_ptr(), run.as_mut_ptr()) != 0
            || root[0] == run[0]
        {
            return false;
        }
        if syscall(6, c"/init-link".as_ptr(), output) != 0
            || mode(&bytes) & 0o170000 != 0o120000
            || syscall(4, c"/init-link".as_ptr(), output) != 0
            || mode(&bytes) != 0o100755
            || bytes[120..] != [0; 24]
            || syscall(90, c"/run/test".as_ptr(), 0o700_u32) != 0
            || syscall(4, c"/run/test".as_ptr(), output) != 0
            || mode(&bytes) != 0o40700
            || syscall(90, c"/proc/cmdline".as_ptr(), 0o600_u32) == 0
        {
            return false;
        }
        let fd = open(c"/proc/cmdline".as_ptr(), 0);
        if fd < 0 || syscall(5, fd, output) != 0 || mode(&bytes) != 0o100444 {
            return false;
        }
        let before = bytes;
        syscall(262, fd, c"".as_ptr(), output, 0x1000_u64) == 0
            && before == bytes
            && close(fd) == 0
            && syscall(5, fd, output) < 0
    }
}

fn pty_fail_kind(stage: &[u8], kind: &[u8], detail: i64) -> bool {
    let mut line = [0_u8; 96];
    let mut len = 0_usize;
    let mut push = |bytes: &[u8]| {
        let count = bytes.len().min(line.len().saturating_sub(len));
        line[len..len + count].copy_from_slice(&bytes[..count]);
        len += count;
    };
    push(b"HATOS x86 pty fail: ");
    push(stage);
    push(b" ");
    push(kind);
    push(b"=");
    let mut digits = [0_u8; 20];
    let mut value = detail.unsigned_abs();
    if detail < 0 {
        push(b"-");
    }
    let mut pos = digits.len();
    loop {
        pos -= 1;
        digits[pos] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    push(&digits[pos..]);
    push(b"\n");
    // SAFETY: `line[..len]` is initialized and fd 1 is the serial console.
    unsafe {
        let _ = write(1, line.as_ptr(), len);
    }
    false
}

unsafe fn pty_fail_errno(stage: &[u8]) -> bool {
    // SAFETY: Caller invokes this immediately after a `-1` syscall return.
    pty_fail_kind(stage, b"errno", i64::from(unsafe { *__errno_location() }))
}

fn pty_fail_value(stage: &[u8], value: i64) -> bool {
    pty_fail_kind(stage, b"value", value)
}

unsafe fn pty_fail_rc(stage: &[u8], rc: i64) -> bool {
    if rc == -1 {
        // SAFETY: `rc == -1` indicates a syscall error recorded in `errno`.
        unsafe { pty_fail_errno(stage) }
    } else {
        pty_fail_value(stage, rc)
    }
}

fn test_pty() -> bool {
    const TIOCGPTN: i32 = i32::from_ne_bytes(0x8004_5430_u32.to_ne_bytes());
    const TIOCSPTLCK: i32 = 0x4004_5431;
    // SAFETY: The paths and mount options are NUL-terminated C strings.
    // ioctl receives initialized pointers of the requested size.
    unsafe {
        let rc = mount(
            c"devpts".as_ptr(),
            c"/dev/pts".as_ptr(),
            c"devpts".as_ptr(),
            0,
            c"mode=0620,ptmxmode=0666".as_ptr().cast(),
        );
        if rc != 0 {
            return pty_fail_rc(b"mount-devpts", i64::from(rc));
        }
        let master = open(c"/dev/ptmx".as_ptr(), 2);
        if master < 0 {
            return pty_fail_rc(b"ptmx-open", i64::from(master));
        }
        let mut index = u32::MAX;
        let rc = ioctl(master, TIOCGPTN, &raw mut index);
        if rc != 0 {
            return pty_fail_rc(b"ptmx-gptn", i64::from(rc));
        }
        if index != 0 {
            return pty_fail_value(b"ptmx-index", i64::from(index));
        }
        let locked = open(c"/dev/pts/0".as_ptr(), 2);
        if locked >= 0 {
            let _ = close(locked);
            return pty_fail_value(b"pts0-locked-open", i64::from(locked));
        }
        let unlocked = 0_u32;
        let rc = ioctl(master, TIOCSPTLCK, &raw const unlocked);
        if rc != 0 {
            return pty_fail_rc(b"pts0-unlock", i64::from(rc));
        }
        let slave = open(c"/dev/pts/0".as_ptr(), 2);
        if slave < 0 {
            return pty_fail_rc(b"pts0-open", i64::from(slave));
        }
        let master_seek = syscall(8, master, 0_i64, 2_i32);
        if master_seek != -1 {
            return pty_fail_value(b"pts0-master-lseek", master_seek);
        }
        if *__errno_location() != 29 {
            return pty_fail_errno(b"pts0-master-lseek-errno");
        }
        let slave_seek = syscall(8, slave, 0_i64, 2_i32);
        if slave_seek != -1 {
            return pty_fail_value(b"pts0-slave-lseek", slave_seek);
        }
        if *__errno_location() != 29 {
            return pty_fail_errno(b"pts0-slave-lseek-errno");
        }
        let mut buffer = [0_u8; 8];
        let n = write(master, b"in\n".as_ptr(), 3);
        if n != 3 {
            return pty_fail_rc(b"pts0-master-write", n as i64);
        }
        let n = read(slave, buffer.as_mut_ptr(), buffer.len());
        if n != 3 {
            return pty_fail_rc(b"pts0-slave-read", n as i64);
        }
        if &buffer[..3] != b"in\n" {
            return pty_fail_value(b"pts0-slave-data", i64::from(buffer[0]));
        }
        let n = read(master, buffer.as_mut_ptr(), buffer.len());
        if n != 4 {
            return pty_fail_rc(b"pts0-echo-read", n as i64);
        }
        if &buffer[..4] != b"in\r\n" {
            return pty_fail_value(b"pts0-echo-data", i64::from(buffer[0]));
        }
        let n = write(slave, b"out\n".as_ptr(), 4);
        if n != 4 {
            return pty_fail_rc(b"pts0-slave-write", n as i64);
        }
        let n = read(master, buffer.as_mut_ptr(), buffer.len());
        if n != 5 {
            return pty_fail_rc(b"pts0-master-read", n as i64);
        }
        if &buffer[..5] != b"out\r\n" {
            return pty_fail_value(b"pts0-master-data", i64::from(buffer[0]));
        }
        let rc = close(master);
        if rc != 0 {
            return pty_fail_rc(b"pts0-master-close", i64::from(rc));
        }
        let n = read(slave, buffer.as_mut_ptr(), buffer.len());
        if n != 0 {
            return pty_fail_rc(b"pts0-slave-eof", n as i64);
        }
        let reopen = open(c"/dev/pts/0".as_ptr(), 2);
        if reopen >= 0 {
            let _ = close(reopen);
            return pty_fail_value(b"pts0-reopen", i64::from(reopen));
        }
        let rc = close(slave);
        if rc != 0 {
            return pty_fail_rc(b"pts0-slave-close", i64::from(rc));
        }
        true
    }
}

fn test_proc_exe() -> bool {
    let mut buffer = [0_u8; 16];
    // SAFETY: The path is NUL-terminated and the output buffer is writable.
    unsafe {
        syscall(89, c"/proc/self/exe".as_ptr(), buffer.as_mut_ptr(), buffer.len()) == 5
            && &buffer[..5] == b"/init"
    }
}

fn test_uname() -> bool {
    let mut name = [0xff_u8; 390];
    let field = |name: &[u8; 390], index: usize, text: &[u8]| {
        let field = &name[index * 65..(index + 1) * 65];
        field[..text.len()] == *text && field[text.len()] == 0
    };
    // SAFETY: The buffer holds a complete `struct utsname`. The null and
    // read-only kernel addresses must be rejected without a write.
    unsafe {
        syscall(63, name.as_mut_ptr()) == 0
            && field(&name, 0, b"HATOS")
            && field(&name, 1, b"hatos")
            && field(&name, 2, b"0.1.0-hatos-rust")
            && field(&name, 3, b"HATOS-kernel 0.1.0 (x86_64-rust)")
            && field(&name, 4, b"x86_64")
            && field(&name, 5, b"")
            && syscall(63, ptr::null_mut::<u8>()) == -1
            && *__errno_location() == 14
    }
}

fn test_user_pty() -> bool {
    // SAFETY: The child drops its own credentials and all ioctl buffers have
    // the Linux ABI sizes.
    unsafe {
        let child = syscall(57);
        if child == 0 {
            let gid_rc = syscall(106, 1001_u32);
            let passed = if gid_rc != 0 {
                pty_fail_rc(b"user-setgid", gid_rc)
            } else {
                let uid_rc = syscall(105, 1001_u32);
                if uid_rc != 0 {
                    pty_fail_rc(b"user-setuid", uid_rc)
                } else {
                    check_user_pty()
                }
            };
            syscall(231, i32::from(!passed));
            return false;
        }
        if child < 0 {
            return pty_fail_rc(b"user-fork", child);
        }
        let mut status = -1_i32;
        let waited = syscall(61, child, &raw mut status, 0_u64, 0_u64);
        if waited != child {
            return pty_fail_rc(b"user-wait", waited);
        }
        if status != 0 {
            return pty_fail_kind(b"user-status", b"status", i64::from(status));
        }
        true
    }
}

fn check_user_pty() -> bool {
    let mut index = u32::MAX;
    let mut actual_size = [0_u16; 4];
    let mut termios = [0_u8; 36];
    let unlocked = 0_u32;
    let size = [40_u16, 120, 0, 0];
    // SAFETY: The C strings are terminated and each request gets its matching
    // fixed-size buffer.
    unsafe {
        let master = open(c"/dev/ptmx".as_ptr(), 2);
        if master < 0 {
            return pty_fail_rc(b"user-ptmx-open", i64::from(master));
        }
        let rc = ioctl(master, i32::from_ne_bytes(0x8004_5430_u32.to_ne_bytes()), &raw mut index);
        if rc != 0 {
            return pty_fail_rc(b"user-ptmx-gptn", i64::from(rc));
        }
        if index != 1 {
            return pty_fail_value(b"user-ptmx-index", i64::from(index));
        }
        let locked_peer = ioctl(master, 0x5441_i32, 0x80102_u64);
        if locked_peer != -1 {
            if locked_peer >= 0 {
                let _ = close(locked_peer);
            }
            return pty_fail_value(b"user-locked-peer", i64::from(locked_peer));
        }
        if *__errno_location() != 5 {
            return pty_fail_errno(b"user-locked-peer-errno");
        }
        let rc = ioctl(master, 0x4004_5431_i32, &raw const unlocked);
        if rc != 0 {
            return pty_fail_rc(b"user-pts1-unlock", i64::from(rc));
        }
        let by_path = open(c"/dev/pts/1".as_ptr(), 2);
        if by_path < 0 {
            return pty_fail_rc(b"user-pts1-open", i64::from(by_path));
        }
        let rc = close(by_path);
        if rc != 0 {
            return pty_fail_rc(b"user-pts1-close", i64::from(rc));
        }
        let slave = ioctl(master, 0x5441_i32, 0x80102_u64);
        if slave < 0 {
            return pty_fail_rc(b"user-gptpeer", i64::from(slave));
        }
        let tty = open(c"/dev/tty".as_ptr(), 2);
        if tty != -1 {
            if tty >= 0 {
                let _ = close(tty);
            }
            return pty_fail_value(b"user-no-ctty", i64::from(tty));
        }
        if *__errno_location() != 6 {
            return pty_fail_errno(b"user-no-ctty-errno");
        }
        let fd_flags = syscall(72, slave, 1_u64);
        if fd_flags != 1 {
            return pty_fail_rc(b"user-slave-getfd", fd_flags);
        }
        let rc = syscall(72, master, 4_u64, 0x800_u64);
        if rc != 0 {
            return pty_fail_rc(b"user-master-setfl", rc);
        }
        let fl = syscall(72, master, 3_u64);
        if fl != 0x802 {
            return pty_fail_rc(b"user-master-getfl", fl);
        }
        let rc = ioctl(slave, 0x540e_i32, 0_u64);
        if rc != -1 {
            return pty_fail_value(b"user-sctty-nosid", i64::from(rc));
        }
        if *__errno_location() != 1 {
            return pty_fail_errno(b"user-sctty-nosid-errno");
        }
        let sid = syscall(112);
        if sid != syscall(39) {
            return pty_fail_rc(b"user-setsid", sid);
        }
        let rc = ioctl(slave, 0x540e_i32, 0_u64);
        if rc != 0 {
            return pty_fail_rc(b"user-sctty", i64::from(rc));
        }
        if !check_controlling_pty(master) {
            return false;
        }
        let rc = ioctl(slave, 0x5414_i32, size.as_ptr());
        if rc != 0 {
            return pty_fail_rc(b"user-swinsz", i64::from(rc));
        }
        let rc = ioctl(master, 0x5413_i32, actual_size.as_mut_ptr());
        if rc != 0 {
            return pty_fail_rc(b"user-gwinsz", i64::from(rc));
        }
        if actual_size != size {
            return pty_fail_value(b"user-winsz-mismatch", i64::from(actual_size[0]));
        }
        let rc = ioctl(slave, 0x5401_i32, termios.as_mut_ptr());
        if rc != 0 {
            return pty_fail_rc(b"user-tcgets", i64::from(rc));
        }
        let rc = ioctl(master, 0x5402_i32, termios.as_ptr());
        if rc != 0 {
            return pty_fail_rc(b"user-tcsets", i64::from(rc));
        }
        if !check_pty_blocking_read(master, slave)
            || !check_pty_interrupt(master, slave, false)
            || !check_pty_interrupt(master, slave, true)
        {
            return false;
        }
        let rc = close(slave);
        if rc != 0 {
            return pty_fail_rc(b"user-slave-close", i64::from(rc));
        }
        let rc = close(master);
        if rc != 0 {
            return pty_fail_rc(b"user-master-close", i64::from(rc));
        }
        true
    }
}

fn check_controlling_pty(master: i32) -> bool {
    let mut group = -1_i32;
    // SAFETY: The path is terminated and both ioctls use an aligned process group ID.
    unsafe {
        let tty = open(c"/dev/tty".as_ptr(), 2);
        if tty < 0 {
            return pty_fail_rc(b"user-tty-open", i64::from(tty));
        }
        let rc = ioctl(tty, 0x540f_i32, &raw mut group);
        if rc != 0 {
            let _ = close(tty);
            return pty_fail_rc(b"user-tty-gpgrp", i64::from(rc));
        }
        let pid = syscall(39);
        if i64::from(group) != pid {
            let _ = close(tty);
            return pty_fail_value(b"user-tty-gpgrp-val", i64::from(group));
        }
        let rc = ioctl(tty, 0x5410_i32, &raw const group);
        if rc != 0 {
            let _ = close(tty);
            return pty_fail_rc(b"user-tty-spgrp", i64::from(rc));
        }
        let rc = ioctl(master, 0x540f_i32, &raw mut group);
        if rc != 0 {
            let _ = close(tty);
            return pty_fail_rc(b"user-master-gpgrp", i64::from(rc));
        }
        if i64::from(group) != pid {
            let _ = close(tty);
            return pty_fail_value(b"user-master-gpgrp-val", i64::from(group));
        }
        let rc = close(tty);
        if rc != 0 {
            return pty_fail_rc(b"user-tty-close", i64::from(rc));
        }
        true
    }
}

fn wait_pty_child(child: i64, kill_first: bool) -> i32 {
    let mut status = -1_i32;
    // SAFETY: `child` is a live child PID and `status` is writable.
    unsafe {
        if kill_first {
            let _ = syscall(62, child, 9_i32);
        }
        let _ = syscall(61, child, &raw mut status, 0_u64, 0_u64);
    }
    status
}

fn check_pty_interrupt(master: i32, slave: i32, sleeping: bool) -> bool {
    let mut ready_pipe = [-1_i32; 2];
    // SAFETY: Both descriptors refer to the controlling PTY. The pipe, ioctl,
    // and wait4 pointers refer to initialized, correctly sized integers.
    unsafe {
        let rc = syscall(22, ready_pipe.as_mut_ptr());
        if rc != 0 {
            return pty_fail_rc(
                if sleeping { b"interrupt-sleep-pipe" } else { b"interrupt-read-pipe" },
                rc,
            );
        }
        let [ready_read, ready_write] = ready_pipe;
        let child = syscall(57);
        if child == 0 {
            let _ = close(ready_read);
            if syscall(109, 0_i32, 0_i32) != 0 {
                // Leave ready_write open until exit_group closes it during
                // teardown so the parent's EOF wait observes exit code 2.
                syscall(231, 2_i32);
                return false;
            }
            // Publish process-group creation to the parent before returning
            // to the foreground wait so TIOCSPGRP cannot race ahead of setpgid.
            if write(ready_write, b"r".as_ptr(), 1) != 1 || close(ready_write) != 0 {
                syscall(231, 3_i32);
                return false;
            }
            if sleeping {
                let request = [60_i64, 0];
                syscall(35, request.as_ptr(), 0_u64);
            } else {
                let mut input = [0_u8; 1];
                let _ = read(slave, input.as_mut_ptr(), input.len());
            }
            syscall(231, 1_i32);
            return false;
        }
        let _ = close(ready_write);
        if child < 0 {
            let err = pty_fail_rc(
                if sleeping { b"interrupt-sleep-fork" } else { b"interrupt-read-fork" },
                child,
            );
            let _ = close(ready_read);
            return err;
        }
        let mut token = 0_u8;
        let got = read(ready_read, &raw mut token, 1);
        let eof = if got == 1 {
            read(ready_read, &raw mut token, 1)
        } else {
            -1
        };
        let _ = close(ready_read);
        if got != 1 || token != b'r' || eof != 0 {
            // EOF with no token means the child exited on its error path; wait
            // without SIGKILL so its exit status is preserved in diagnostics.
            let status = wait_pty_child(child, got != 0);
            return pty_fail_kind(
                if sleeping { b"interrupt-sleep-ready" } else { b"interrupt-read-ready" },
                b"status",
                i64::from(status),
            );
        }
        let group = i32::try_from(child).unwrap_or_default();
        let rc = ioctl(slave, 0x5410_i32, &raw const group);
        if rc != 0 {
            let failed = pty_fail_rc(
                if sleeping { b"interrupt-sleep-tiocspgrp" } else { b"interrupt-read-tiocspgrp" },
                i64::from(rc),
            );
            let _ = wait_pty_child(child, true);
            return failed;
        }
        // The readiness pipe already ordered setpgid(0, 0) before TIOCSPGRP;
        // yield once to give the child a turn before sending foreground VINTR.
        syscall(24);
        let n = write(master, b"\x03".as_ptr(), 1);
        if n != 1 {
            let failed = pty_fail_rc(
                if sleeping { b"interrupt-sleep-vintr" } else { b"interrupt-read-vintr" },
                n as i64,
            );
            let _ = wait_pty_child(child, true);
            return failed;
        }
        let mut status = -1_i32;
        let waited = syscall(61, child, &raw mut status, 0_u64, 0_u64);
        if waited != child {
            return pty_fail_rc(
                if sleeping { b"interrupt-sleep-wait" } else { b"interrupt-read-wait" },
                waited,
            );
        }
        if status != 2 {
            return pty_fail_kind(
                if sleeping { b"interrupt-sleep-status" } else { b"interrupt-read-status" },
                b"status",
                i64::from(status),
            );
        }
        true
    }
}

fn check_pty_blocking_read(master: i32, slave: i32) -> bool {
    let mut output = [0_u8; 8];
    let mut ready_pipe = [-1_i32; 2];
    // SAFETY: The PTY, pipe, and data buffers stay open and live through both reads.
    unsafe {
        let rc = syscall(72, slave, 4_u64, 0x800_u64);
        if rc != 0 {
            return pty_fail_rc(b"blocking-read-set-nonblock", rc);
        }
        let n = read(slave, output.as_mut_ptr(), output.len());
        if n != -1 {
            return pty_fail_value(b"blocking-read-nonblock-ret", n as i64);
        }
        if *__errno_location() != 11 {
            return pty_fail_errno(b"blocking-read-nonblock-errno");
        }
        let rc = syscall(72, slave, 4_u64, 0_u64);
        if rc != 0 {
            return pty_fail_rc(b"blocking-read-clear-nonblock", rc);
        }
        let rc = syscall(22, ready_pipe.as_mut_ptr());
        if rc != 0 {
            return pty_fail_rc(b"blocking-read-pipe", rc);
        }
        let [ready_read, ready_write] = ready_pipe;
        let child = syscall(57);
        if child == 0 {
            let _ = close(ready_read);
            if write(ready_write, b"r".as_ptr(), 1) != 1 || close(ready_write) != 0 {
                syscall(231, 2_i32);
                return false;
            }
            let passed = read(slave, output.as_mut_ptr(), output.len()) == 3 && &output[..3] == b"ok\n";
            syscall(231, i32::from(!passed));
            return false;
        }
        let _ = close(ready_write);
        if child < 0 {
            let failed = pty_fail_rc(b"blocking-read-fork", child);
            let _ = close(ready_read);
            return failed;
        }
        let mut token = 0_u8;
        let got = read(ready_read, &raw mut token, 1);
        let eof = if got == 1 {
            read(ready_read, &raw mut token, 1)
        } else {
            -1
        };
        let _ = close(ready_read);
        if got != 1 || token != b'r' || eof != 0 {
            let status = wait_pty_child(child, got != 0);
            return pty_fail_kind(b"blocking-read-ready", b"status", i64::from(status));
        }
        // Yield once to give the child a turn before writing master input.
        syscall(24);
        let mut status = -1_i32;
        let n = write(master, b"ok\n".as_ptr(), 3);
        if n != 3 {
            let failed = pty_fail_rc(b"blocking-read-write", n as i64);
            let _ = wait_pty_child(child, true);
            return failed;
        }
        let waited = syscall(61, child, &raw mut status, 0_u64, 0_u64);
        if waited != child {
            return pty_fail_rc(b"blocking-read-wait", waited);
        }
        if status != 0 {
            return pty_fail_kind(b"blocking-read-status", b"status", i64::from(status));
        }
        true
    }
}

fn test_blocking_datagram() -> bool {
    let mut fds = [-1_i32; 2];
    let mut byte = 0_u8;
    let mut status = -1_i32;
    // SAFETY: The socket pair, receive buffer, and wait status have their required sizes.
    unsafe {
        if syscall(53, 1_i32, 2_i32, 0_i32, fds.as_mut_ptr()) != 0 {
            return false;
        }
        let [left, right] = fds;
        let child = syscall(57);
        if child == 0 {
            let sent = write(right, b"x".as_ptr(), 1) == 1;
            syscall(231, i32::from(!sent));
            return false;
        }
        child > 0
            && close(right) == 0
            && syscall(45, left, &raw mut byte, 1_usize, 0_i32, 0_u64, 0_u64) == 1
            && byte == b'x'
            && syscall(61, child, &raw mut status, 0_i32, 0_u64) == child
            && status == 0
            && close(left) == 0
    }
}

fn test_fd_limits() -> bool {
    let mut previous = [0_u64; 2];
    let limit = if cfg!(hatos_cosmic_memory) { 512 } else { 128 };
    let reduced = [32_u64, limit];
    // SAFETY: The limit buffers match the Linux rlimit ABI.
    unsafe {
        syscall(302, 0_u32, 3_u32, 0_u64, previous.as_mut_ptr()) == 0
            && previous == [8 * 1024 * 1024, u64::MAX]
            && syscall(97, 7_u32, previous.as_mut_ptr()) == 0
            && previous == [limit; 2]
            && (!cfg!(hatos_cosmic_memory)
                || (syscall(72, 1_i32, 1030_u64, 256_u64) == 256 && close(256) == 0))
            && syscall(302, 0_u32, 7_u32, reduced.as_ptr(), 0_u64) == 0
            && syscall(33, 1_i32, 32_i32) == -1
            && *__errno_location() == 9
            && syscall(160, 7_u32, previous.as_ptr()) == 0
    }
}

fn test_blocking_pipe() -> bool {
    let mut descriptors = [-1_i32; 2];
    let mut status = -1_i32;
    let mut byte = 0_u8;
    // SAFETY: Pipe descriptors, read byte, and wait status are writable.
    unsafe {
        if syscall(22, descriptors.as_mut_ptr()) != 0 {
            return false;
        }
        let [reader, writer] = descriptors;
        let old_mask = syscall(95, 0o077_u32);
        let child = syscall(57);
        if child == 0 {
            let sent = syscall(95, 0_u32) == 0o077 && write(writer, b"b".as_ptr(), 1) == 1;
            syscall(231, i32::from(!sent));
            return false;
        }
        child > 0
            && close(writer) == 0
            && read(reader, &raw mut byte, 1) == 1
            && byte == b'b'
            && syscall(61, child, &raw mut status, 0_i32, 0_u64) == child
            && status == 0
            && syscall(95, old_mask) == 0o077
            && close(reader) == 0
    }
}

fn test_socket_error(fd: i32) -> bool {
    let mut error = -1_i32;
    let mut size = 4_u32;
    // SAFETY: The output pointers have the sizes required for SO_ERROR.
    unsafe {
        syscall(55, fd, 1_i32, 4_i32, &raw mut error, &raw mut size) == 0
            && error == 0
            && size == 4
    }
}

fn test_socket_shutdown() -> bool {
    // SAFETY: The descriptor array and byte buffer match the Linux socket ABI.
    unsafe {
        for kind in [1, 2, 5] {
            let mut fds = [-1_i32; 2];
            let mut byte = 0_u8;
            if syscall(53, 1_i32, kind | 0x800, 0_i32, fds.as_mut_ptr()) != 0 {
                return false;
            }
            let [a, b] = fds;
            if !test_socket_error(a)
                || write(a, b"x".as_ptr(), 1) != 1
                || syscall(48, a, 1_i32) != 0
                || read(b, &raw mut byte, 1) != 1
                || byte != b'x'
                || write(a, b"x".as_ptr(), 1) != -1
                || *__errno_location() != 32
                || write(b, b"y".as_ptr(), 1) != 1
                || read(a, &raw mut byte, 1) != 1
                || byte != b'y'
                || (kind != 2 && read(b, &raw mut byte, 1) != 0)
                || close(a) != 0
                || close(b) != 0
            {
                return false;
            }
        }
    }
    true
}

fn test_datagram_pair(kind: i32) -> bool {
    let mut fds = [-1_i32; 2];
    let mut buffer = [0_u8; 8];
    // SAFETY: The descriptor array and message buffers cover each syscall's requested length.
    unsafe {
        if syscall(53, 1_i32, 0x80800_i32 | kind, 0_i32, fds.as_mut_ptr()) != 0 {
            return false;
        }
        let [left, right] = fds;
        syscall(72, left, 1_i32) == 1
            && write(left, b"first".as_ptr(), 5) == 5
            && syscall(44, left, b"next".as_ptr(), 4_usize, 0_i32, 0_u64, 0_u64) == 4
            && read(right, buffer.as_mut_ptr(), 2) == 2
            && &buffer[..2] == b"fi"
            && syscall(45, right, buffer.as_mut_ptr(), buffer.len(), 0_i32, 0_u64, 0_u64) == 4
            && &buffer[..4] == b"next"
            && read(right, buffer.as_mut_ptr(), buffer.len()) == -1
            && *__errno_location() == 11
            && write(right, b"reply".as_ptr(), 5) == 5
            && read(left, buffer.as_mut_ptr(), buffer.len()) == 5
            && &buffer[..5] == b"reply"
            && close(right) == 0
            && write(left, b"x".as_ptr(), 1) == -1
            && *__errno_location() == if kind == 5 { 32 } else { 111 }
            && close(left) == 0
    }
}

fn test_datagram() -> bool {
    fn address(path: &[u8]) -> [u8; 110] {
        let mut bytes = [0; 110];
        bytes[0] = 1;
        bytes[2..2 + path.len()].copy_from_slice(path);
        bytes
    }

    let receiver_address = address(b"/run/control.sock");
    let sender_address = address(b"/run/client.sock");
    let mut sender_output = [0; 110];
    let mut sender_length = 110_u32;
    let mut output = [0_u8; 8];
    // SAFETY: Every address and data buffer is valid for its supplied length.
    unsafe {
        let receiver = syscall(41, 1_u64, 2_u64, 0_u64);
        let sender = syscall(41, 1_u64, 2_u64, 0_u64);
        receiver >= 0
            && sender >= 0
            && syscall(
                49,
                receiver,
                receiver_address.as_ptr(),
                receiver_address.len(),
            ) == 0
            && syscall(49, sender, sender_address.as_ptr(), sender_address.len()) == 0
            && syscall(72, receiver, 4_u64, 2048_u64) == 0
            && syscall(72, receiver, 3_u64, 0_u64) == 2050
            && syscall(
                44,
                sender,
                b"ping".as_ptr(),
                4_usize,
                0_u64,
                receiver_address.as_ptr(),
                receiver_address.len(),
            ) == 4
            && syscall(
                45,
                receiver,
                output.as_mut_ptr(),
                output.len(),
                0_u64,
                sender_output.as_mut_ptr(),
                &raw mut sender_length,
            ) == 4
            && &output[..4] == b"ping"
            && sender_length == 19
            && sender_output == sender_address
            && syscall(
                45,
                receiver,
                output.as_mut_ptr(),
                output.len(),
                0_u64,
                ptr::null_mut::<u8>(),
                ptr::null_mut::<u32>(),
            ) < 0
            && close(receiver as i32) == 0
            && syscall(
                44,
                sender,
                b"ping".as_ptr(),
                4_usize,
                0_u64,
                receiver_address.as_ptr(),
                receiver_address.len(),
            ) < 0
            && close(sender as i32) == 0
    }
}

fn test_directory() -> bool {
    let mut entries = [0xff_u8; 72];
    let mut stat = [0_u8; 144];
    // SAFETY: NUL-terminated paths and writable output buffers are supplied
    // with the matching Linux syscall lengths.
    unsafe {
        let fd = open(c"/proc".as_ptr(), 0x98000);
        if fd < 0
            || open(c"/init-link".as_ptr(), 0x20000) >= 0
            || open(c"/proc/cmdline".as_ptr(), 0x10000) >= 0
            || syscall(217, fd, entries.as_mut_ptr(), 8_usize) >= 0
            || syscall(217, fd, entries.as_mut_ptr(), 48_usize) != 48
            || &entries[19..21] != b".\0"
            || &entries[43..46] != b"..\0"
            || syscall(262, fd, c"cmdline".as_ptr(), stat.as_mut_ptr(), 0_u64) != 0
        {
            return false;
        }
        let mut found = 0;
        loop {
            let n = syscall(217, fd, entries.as_mut_ptr(), entries.len());
            if n == 0 {
                break;
            }
            if !(20..=entries.len() as i64).contains(&n) {
                return false;
            }
            let mut rest = &entries[..n as usize];
            while !rest.is_empty() {
                if rest.len() < 20 {
                    return false;
                }
                let size = u16::from_ne_bytes([rest[16], rest[17]]) as usize;
                if !(20..=rest.len()).contains(&size) || !size.is_multiple_of(8) {
                    return false;
                }
                found |= match rest[19..size].split(|b| *b == 0).next() {
                    Some(b"cmdline") => 1,
                    Some(b"self") => 2,
                    Some(b"net") => 4,
                    _ => 0,
                };
                rest = &rest[size..];
            }
        }
        let child = syscall(257, fd, c"cmdline".as_ptr(), 0_u64, 0_u64);
        found == 7 && child >= 0 && close(child as i32) == 0 && close(fd) == 0
    }
}

fn test_clock() -> bool {
    let mut start = [0_i64; 2];
    let mut end = [0_i64; 2];
    let mut wall = [0_i64; 2];
    // SAFETY: Each pointer references a complete writable Linux timespec.
    unsafe {
        if syscall(228, 1_u64, start.as_mut_ptr()) != 0
            || syscall(228, 0_u64, wall.as_mut_ptr()) != 0
            || wall[0] < 946_684_800
            || !(0..1_000_000_000).contains(&wall[1])
            || syscall(228, 99_u64, end.as_mut_ptr()) >= 0
        {
            return false;
        }
        for _ in 0..100 {
            if syscall(228, 1_u64, end.as_mut_ptr()) != 0
                || end < start
                || !(0..1_000_000_000).contains(&end[1])
            {
                return false;
            }
            if end > start {
                return true;
            }
        }
    }
    false
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

fn test_stream_pair() -> bool {
    let mut fds = [-1_i32; 2];
    let mut bytes = [0_u8; 4];
    // SAFETY: Both writable buffers have the sizes supplied to the Linux ABI.
    unsafe {
        let kind = 1_u64 | 0x80000 | 0x800;
        if syscall(53, 1_u64, kind, 0_u64, fds.as_mut_ptr()) != 0 {
            return false;
        }
        let [reader, writer] = fds;
        let sent = b"ping";
        syscall(72, reader, 1_u64) == 1
            && syscall(72, reader, 3_u64) == 2050
            && syscall(0, reader, bytes.as_mut_ptr(), bytes.len()) == -1
            && *__errno_location() == 11
            && syscall(
                44,
                writer,
                sent.as_ptr(),
                sent.len(),
                0x4000_u64,
                0_u64,
                0_u64,
            ) == 4
            && syscall(3, writer) == 0
            && syscall(
                45,
                reader,
                bytes.as_mut_ptr(),
                bytes.len(),
                0_u64,
                0_u64,
                0_u64,
            ) == 4
            && &bytes == sent
            && syscall(0, reader, bytes.as_mut_ptr(), bytes.len()) == 0
            && syscall(1, reader, sent.as_ptr(), sent.len()) == -1
            && *__errno_location() == 32
            && syscall(3, reader) == 0
    }
}

fn test_unlink() -> bool {
    let mut elf = [0_u8; 4];
    // SAFETY: Paths are static C strings and the read buffer has four bytes.
    unsafe {
        let root = open(c"/".as_ptr(), 0x10000);
        let init = open(c"/init".as_ptr(), 0);
        root >= 0
            && init >= 0
            && syscall(87, c"/init-link".as_ptr()) == 0
            && syscall(87, c"/init-link".as_ptr()) == -1
            && *__errno_location() == 2
            && syscall(263, root, c"init".as_ptr(), 0_u64) == 0
            && open(c"/init".as_ptr(), 0) == -1
            && *__errno_location() == 2
            && read(init, elf.as_mut_ptr(), elf.len()) == 4
            && &elf == b"\x7fELF"
            && syscall(87, c"/run".as_ptr()) == -1
            && *__errno_location() == 16
            && close(init) == 0
            && close(root) == 0
    }
}

fn test_sleep() -> bool {
    let mut start = [0_i64; 2];
    let mut end = [0_i64; 2];
    let nanos = |[sec, ns]: [i64; 2]| sec * 1_000_000_000 + ns;
    let delay = [0_i64, 2_000_000];
    let invalid = [0_i64, 1_000_000_000];
    // SAFETY: All pointers address live, correctly sized Linux timespec values.
    unsafe {
        if syscall(228, 1_u64, start.as_mut_ptr()) != 0
            || syscall(35, delay.as_ptr(), 0_u64) != 0
            || syscall(228, 1_u64, end.as_mut_ptr()) != 0
            || nanos(end) - nanos(start) < delay[1]
        {
            return false;
        }
        let deadline = nanos(end) + delay[1];
        let absolute = [deadline / 1_000_000_000, deadline % 1_000_000_000];
        syscall(230, 1_u64, 1_u64, absolute.as_ptr(), 0_u64) == 0
            && syscall(228, 1_u64, end.as_mut_ptr()) == 0
            && nanos(end) >= deadline
            && syscall(230, 0_u64, 0_u64, invalid.as_ptr(), 0_u64) == -1
            && *__errno_location() == 22
    }
}

fn test_sleep_schedules_child() -> bool {
    let mut fds = [-1_i32; 2];
    let mut time = [0_i64; 2];
    let delay = [0_i64, 100_000_000];
    let nanos = |[sec, ns]: [i64; 2]| sec * 1_000_000_000 + ns;
    // SAFETY: The syscall buffers remain live throughout the operations.
    unsafe {
        if syscall(293, fds.as_mut_ptr(), 0_u64) != 0 {
            return false;
        }
        let child = syscall(57);
        if child == 0 {
            let ok = syscall(228, 1_u64, time.as_mut_ptr()) == 0
                && write(fds[1], time.as_ptr().cast(), size_of_val(&time)) == 16;
            syscall(60, i32::from(!ok));
            return false;
        }
        if child < 0 || close(fds[1]) != 0 || syscall(228, 1_u64, time.as_mut_ptr()) != 0 {
            return false;
        }
        let deadline = nanos(time) + delay[1];
        let mut status = -1_i32;
        syscall(35, delay.as_ptr(), 0_u64) == 0
            && read(fds[0], time.as_mut_ptr().cast(), size_of_val(&time)) == 16
            && nanos(time) < deadline
            && syscall(61, child, &raw mut status, 0_u64, 0_u64) == child
            && status == 0
            && close(fds[0]) == 0
    }
}

/// Exercise Cargo's object links, proxy symlinks and fingerprint timestamps
/// through the Linux x86-64 syscall numbers on each writable backend.
fn test_build_files(root: &core::ffi::CStr) -> bool {
    let file = c"object";
    let alias = c"alias";
    let proxy = c"proxy";
    let second = c"second";
    let copy = c"copy";
    let mut stat = [0_u64; 18];
    let mut other = [0_u64; 18];
    // SAFETY: Paths are live C strings, stat buffers hold 144 bytes, and each
    // timestamp pair contains four consecutive signed 64-bit values.
    unsafe {
        let dir = open(root.as_ptr(), 0);
        if dir < 0 || syscall(80, root.as_ptr()) != 0 {
            return fail(201);
        }
        let mask = syscall(95, 0o7027_u32);
        let fd = open(file.as_ptr(), 0xc2, 0o666_u32);
        if fd < 0 || syscall(258, dir, c"objdir".as_ptr(), 0o777_u32) != 0
            || syscall(95, mask) != 0o027
            || syscall(4, c"objdir".as_ptr(), stat.as_mut_ptr()) != 0
            || stat[3] & 0o777 != 0o750
            || syscall(5, fd, stat.as_mut_ptr()) != 0 || stat[3] & 0o777 != 0o640
        {
            return fail(202);
        }
        if syscall(86, file.as_ptr(), alias.as_ptr()) != 0
            || syscall(88, file.as_ptr(), proxy.as_ptr()) != 0
            || syscall(88, file.as_ptr(), alias.as_ptr()) != -1
            || *__errno_location() != 17
            || syscall(80, c"/".as_ptr()) != 0
            || syscall(266, alias.as_ptr(), dir, second.as_ptr()) != 0
            || syscall(265, dir, second.as_ptr(), dir, copy.as_ptr(), 0x400_u64) != 0
            || syscall(265, dir, file.as_ptr(), dir, alias.as_ptr(), 0_u64) != -1
            || *__errno_location() != 17
        {
            return fail(203);
        }
        // sendfile and copy_file_range must allow libc/std fallback.
        for number in [40, 326] {
            if syscall(number, fd, 0_u64, 0_u64, 0_u64, 0_u64, 0_u64) != -1
                || *__errno_location() != 38
            {
                return fail(208);
            }
        }
        // fallocate is implemented (contract K28): a zero length on a writable descriptor is EINVAL.
        if syscall(285, fd, 0_u64, 0_u64, 0_u64, 0_u64, 0_u64) != -1
            || *__errno_location() != 22
        {
            return fail(208);
        }
        let stamps = [101_i64, 123, 202, 456];
        let update = [0_i64, (1 << 30) - 2, 303, 789];
        if syscall(280, dir, proxy.as_ptr(), stamps.as_ptr(), 0_u64) != 0
            || syscall(280, fd, 0_u64, update.as_ptr(), 0_u64) != 0
            || syscall(262, dir, copy.as_ptr(), other.as_mut_ptr(), 0_u64) != 0
            || other[..2] != stat[..2] || other[2] != 3
            || other[9..13] != [101, 123, 303, 789]
        {
            return fail(204);
        }
        let invalid = [0_i64, 0, 1, 1_000_000_000];
        if syscall(280, dir, proxy.as_ptr(), stamps.as_ptr(), 0x100_u64) != 0
            || syscall(262, dir, proxy.as_ptr(), other.as_mut_ptr(), 0x100_u64) != 0
            || other[1] == stat[1] || other[11..13] != [202, 456]
            || syscall(280, fd, 0_u64, invalid.as_ptr(), 0_u64) != -1
            || *__errno_location() != 22
            || syscall(5, fd, other.as_mut_ptr()) != 0 || other[9..13] != [101, 123, 303, 789]
            || syscall(280, fd, c"".as_ptr(), 0_u64, 0x1000_u64) != 0
            || syscall(5, fd, other.as_mut_ptr()) != 0 || other[9..11] != other[11..13]
        {
            return fail(205);
        }
        for name in [proxy, second, copy, alias, file] {
            if syscall(263, dir, name.as_ptr(), 0_u64) != 0 {
                return fail(206);
            }
        }
        if syscall(263, dir, c"objdir".as_ptr(), 0x200_u64) != 0
            || close(fd) != 0 || close(dir) != 0
        {
            return fail(207);
        }
        let dir = open(root.as_ptr(), 0);
        if dir < 0 || syscall(258, dir, c"held-dir".as_ptr(), 0o755_u32) != 0 {
            return fail(209);
        }
        let held = syscall(257, dir, c"held-dir".as_ptr(), 0x10000_u32, 0_u32);
        if held < 0 || syscall(5, held, stat.as_mut_ptr()) != 0
            || syscall(263, dir, c"held-dir".as_ptr(), 0x200_u64) != 0
            || syscall(258, dir, c"held-dir".as_ptr(), 0o755_u32) != 0
            || syscall(262, dir, c"held-dir".as_ptr(), other.as_mut_ptr(), 0_u64) != 0
            || stat[1] == other[1]
            || syscall(5, held, other.as_mut_ptr()) != 0 || stat[1] != other[1]
            || close(held as i32) != 0
            || syscall(263, dir, c"held-dir".as_ptr(), 0x200_u64) != 0
            || close(dir) != 0
        {
            return fail(210);
        }
    }
    true
}

fn test_file_write() -> bool {
    let stage = c"/run/status.tmp";
    let final_path = c"/run/status";
    let mut output = [0_u8; 4];
    let mut metadata = [0_u64; 18];
    // SAFETY: C strings and data buffers remain live for their syscall lengths.
    unsafe {
        let fd = open(stage.as_ptr(), 0x241, 0o644_u32);
        if fd < 0 || write(fd, b"old".as_ptr(), 3) != 3 || close(fd) != 0 {
            return false;
        }
        if open(stage.as_ptr(), 0xc1, 0o644_u32) != -1 || *__errno_location() != 17 {
            return false;
        }
        let fd = open(stage.as_ptr(), 0x201);
        if fd < 0 || write(fd, b"ok".as_ptr(), 2) != 2 || close(fd) != 0 {
            return false;
        }
        let fd = open(stage.as_ptr(), 0x401);
        if fd < 0
            || syscall(8, fd, 0_i64, 2_i32) != 2
            || syscall(8, fd, 0_i64, 0_i32) != 0
            || write(fd, b"!".as_ptr(), 1) != 1
            || syscall(8, fd, 0_i64, 1_i32) != 3
            || close(fd) != 0
        {
            return false;
        }
        if syscall(82, stage.as_ptr(), final_path.as_ptr()) != 0
            || open(stage.as_ptr(), 0) != -1
            || *__errno_location() != 2
        {
            return false;
        }
        let fd = open(final_path.as_ptr(), 0);
        fd >= 0
            && syscall(91, fd, 0o640_u32) == 0
            && syscall(5, fd, metadata.as_mut_ptr()) == 0
            && metadata[3] & 0o777 == 0o640
            && read(fd, output.as_mut_ptr(), output.len()) == 3
            && &output[..3] == b"ok!"
            && syscall(8, fd, -1_i64, 2_u64) == 2
            && syscall(8, fd, -3_i64, 1_u64) == -1
            && *__errno_location() == 22
            && read(fd, output.as_mut_ptr(), 1) == 1
            && output[0] == b'!'
            && syscall(8, fd, 7_i64, 0_u64) == 7
            && read(fd, output.as_mut_ptr(), 1) == 0
            && syscall(8, fd, 0_i64, 0_u64) == 0
            && read(fd, output.as_mut_ptr(), 1) == 1
            && output[0] == b'o'
            && close(fd) == 0
    }
}

fn test_pipe() -> bool {
    let mut fds = [-1_i32; 2];
    let mut byte = [0_u8; 1];
    // SAFETY: Both writable buffers match the syscall output sizes.
    unsafe {
        if syscall(22, fds.as_mut_ptr()) != 0
            || close(fds[0]) != 0
            || close(fds[1]) != 0
            || syscall(293, fds.as_mut_ptr(), 0x80800_u64) != 0
        {
            return false;
        }
        let [reader, writer] = fds;
        syscall(72, reader, 1_u64) == 1
            && syscall(72, reader, 3_u64) == 2048
            && syscall(72, writer, 3_u64) == 2049
            && read(reader, byte.as_mut_ptr(), 1) == -1
            && *__errno_location() == 11
            && read(writer, byte.as_mut_ptr(), 1) == -1
            && *__errno_location() == 9
            && write(reader, b"x".as_ptr(), 1) == -1
            && *__errno_location() == 9
            && write(writer, b"x".as_ptr(), 1) == 1
            && close(writer) == 0
            && read(reader, byte.as_mut_ptr(), 1) == 1
            && byte == [b'x']
            && read(reader, byte.as_mut_ptr(), 1) == 0
            && close(reader) == 0
    }
}

fn test_descriptor_duplication() -> bool {
    let mut fds = [-1_i32; 2];
    let mut byte = [0_u8; 1];
    // SAFETY: The output buffers hold two descriptors and one byte respectively.
    unsafe {
        if syscall(293, fds.as_mut_ptr(), 0x80800_u64) != 0 {
            return false;
        }
        let [reader, writer] = fds;
        let saved_stdout = syscall(72, 1_i32, 1030_u64, 10_u64);
        saved_stdout >= 10
            && syscall(72, saved_stdout, 1_u64) == 1
            && syscall(33, writer, 1_i32) == 1
            && syscall(72, 1_i32, 1_u64) == 0
            && close(writer) == 0
            && read(reader, byte.as_mut_ptr(), 1) == -1
            && *__errno_location() == 11
            && write(1, b"x".as_ptr(), 1) == 1
            && syscall(33, saved_stdout, 1_i32) == 1
            && syscall(3, saved_stdout) == 0
            && read(reader, byte.as_mut_ptr(), 1) == 1
            && byte == [b'x']
            && read(reader, byte.as_mut_ptr(), 1) == 0
            && close(reader) == 0
    }
}

extern "C" fn child(argument: *mut u8) -> i32 {
    // SAFETY: The parent provides a live, aligned pointer to both pipe descriptors.
    unsafe {
        let [reader, writer] = argument.cast::<[i32; 2]>().read();
        let pid = getpid();
        let mut cwd = [0_u8; 5];
        if pid <= 1
            || syscall(80, c"/run".as_ptr()) != 0
            || syscall(79, cwd.as_mut_ptr(), cwd.len()) != 5
            || &cwd != b"/run\0"
            || mkdir(c"child".as_ptr(), 0o755) != 0
            || syscall(80, c"/run/status".as_ptr()) != -1
            || *__errno_location() != 20
            || syscall(111) != 1
            || syscall(109, 0_i32, 0_i32) != 0
            || syscall(121, 0_i32) != i64::from(pid)
            || close(reader) != 0
            || write(writer, b"c".as_ptr(), 1) != 1
            || close(writer) != 0
        {
            return 1;
        }
    }
    37
}

fn test_vfork() -> bool {
    let mut fds = [-1_i32; 2];
    let mut child_stack = [0_u8; 16 * 1024];
    let mut status = 0_i32;
    let mut byte = [0_u8; 1];
    // SAFETY: The parent keeps the isolated stack and syscall buffers alive until wait returns.
    unsafe {
        if syscall(22, fds.as_mut_ptr()) != 0 {
            return false;
        }
        let pid = clone(
            child,
            child_stack.as_mut_ptr().add(child_stack.len()),
            0x4111,
            fds.as_mut_ptr().cast(),
        );
        pid > 1
            && getpid() == 1
            && {
                let mut cwd = [0_u8; 2];
                syscall(79, cwd.as_mut_ptr(), cwd.len()) == 2 && &cwd == b"/\0"
            }
            && {
                let dir = open(c"/run/child".as_ptr(), 0x10000);
                dir >= 0 && syscall(258, dir, c"nested".as_ptr(), 0o755_u64) == 0 && close(dir) == 0
            }
            && syscall(61, pid, 1_u64, 0_u64, 0_u64) == -1
            && *__errno_location() == 14
            && syscall(61, 0_i32, &raw mut status, 1_u64, 0_u64) == -1
            && *__errno_location() == 10
            && syscall(61, -pid, &raw mut status, 0_u64, 0_u64) == i64::from(pid)
            && status == 37 << 8
            && read(fds[0], byte.as_mut_ptr(), 1) == 1
            && byte == [b'c']
            && close(fds[1]) == 0
            && read(fds[0], byte.as_mut_ptr(), 1) == 0
            && close(fds[0]) == 0
    }
}

fn verify_exec_auxv(secure: bool) -> bool {
    let ids = if secure { [0, 1001, 0, 1001] } else { [1001; 4] };
    // SAFETY: getauxval reads the process's own auxiliary vector.
    unsafe {
        (11..=14).zip(ids).all(|(kind, expected)| getauxval(kind) == expected)
            && getauxval(23) == usize::from(secure)
    }
}

fn test_exec_auxv(secure: bool) -> bool {
    let mode = if secure { c"auxv-secure" } else { c"auxv-regular" };
    let args = [c"/exec-child".as_ptr(), mode.as_ptr(), ptr::null()];
    let env = [ptr::null::<core::ffi::c_char>()];
    let real = if secure { 0_u32 } else { 1001 };
    // SAFETY: Argument vectors and wait status remain live through the calls.
    unsafe {
        let pid = syscall(57);
        if pid == 0 {
            if syscall(157, 39_i32, 0_u64, 0_u64, 0_u64, 0_u64) == 0
                && syscall(157, 38_i32, 1_u64, 0_u64, 0_u64, 0_u64) == 0
                && syscall(157, 38_i32, 0_u64, 0_u64, 0_u64, 0_u64) == -1
                && *__errno_location() == 22
                && syscall(119, real, 1001_u32, 1001_u32) == 0
                && syscall(117, real, 1001_u32, 1001_u32) == 0
            {
                syscall(59, args[0], args.as_ptr(), env.as_ptr());
            }
            syscall(231, 1_i32);
            return false;
        }
        let mut status = -1_i32;
        pid > 0 && syscall(61, pid, &raw mut status, 0_i32, 0_u64) == pid && status == 0
    }
}

fn test_serial_nonblocking() -> bool {
    let mut byte = 0_u8;
    // SAFETY: The terminal pathname is static and read receives one writable byte.
    unsafe {
        let fd = open(c"/dev/ttyS0".as_ptr(), 0x800);
        fd >= 0
            && syscall(72, fd, 3_i32) == 0x800
            && read(fd, &raw mut byte, 1) == -1
            && *__errno_location() == 11
            && syscall(72, fd, 4_i32, 0_u64) == 0
            && syscall(72, fd, 3_i32) == 0
            && close(fd) == 0
    }
}

fn test_exec_group(restricted: bool) -> bool {
    let mode = if restricted {
        c"sgid-restricted"
    } else {
        c"sgid-allowed"
    };
    let args = [c"/exec-sgid".as_ptr(), mode.as_ptr(), ptr::null()];
    let env = [ptr::null::<core::ffi::c_char>()];
    // SAFETY: Exec receives valid terminated argument vectors and wait4
    // receives a pointer to a writable status word.
    unsafe {
        let pid = syscall(57);
        if pid == 0 {
            if syscall(119, 1001_u32, 1001_u32, 1001_u32) == 0
                && syscall(117, 1001_u32, 1001_u32, 1001_u32) == 0
                && (!restricted || syscall(157, 38_i32, 1_u64, 0_u64, 0_u64, 0_u64) == 0)
            {
                syscall(59, args[0], args.as_ptr(), env.as_ptr());
            }
            syscall(231, 1_i32);
            return false;
        }
        let mut status = -1_i32;
        pid > 0 && syscall(61, pid, &raw mut status, 0_i32, 0_u64) == pid && status == 0
    }
}

extern "C" fn exec_probe(_: *mut u8) -> i32 {
    let args = [c"/exec-child".as_ptr(), c"child-mode".as_ptr(), ptr::null()];
    let env = [c"HATOS_EXEC=1".as_ptr(), ptr::null()];
    // SAFETY: The pathname and null-terminated vectors are live for both calls.
    unsafe {
        if syscall(59, c"/missing".as_ptr(), args.as_ptr(), env.as_ptr()) != -1
            || *__errno_location() != 2
        {
            return 3;
        }
        syscall(59, args[0], args.as_ptr(), env.as_ptr());
    }
    4
}

fn test_exec() -> bool {
    let mut stack = [0_u8; 16 * 1024];
    let mut status = 0;
    // SAFETY: The child stack and wait output remain live until the child exits.
    unsafe {
        // Keep both exec children alive for WNOHANG, independently of
        // when the first tick runs them. Descriptor 43 survives exec.
        let mut gate = [-1_i32; 2];
        if syscall(72, 1_i32, 1030_u64, 42_u64) != 42
            || syscall(22, gate.as_mut_ptr()) != 0
            || syscall(72, gate[0], 0_u64, 43_u64) != 43
            || close(gate[0]) != 0
        {
            return false;
        }
        let pid = clone(
            exec_probe,
            stack.as_mut_ptr().add(stack.len()),
            0x4111,
            ptr::null_mut(),
        );
        let sibling = clone(
            exec_probe,
            stack.as_mut_ptr().add(stack.len()),
            0x4111,
            ptr::null_mut(),
        );
        pid > 1
            && sibling > pid
            && syscall(61, pid, &raw mut status, 1_u64, 0_u64) == 0
            && write(gate[1], b"xxx".as_ptr(), 3) == 3
            && close(gate[1]) == 0
            && syscall(61, pid, &raw mut status, 0_u64, 0_u64) == i64::from(pid)
            && status == 43 << 8
            && syscall(61, sibling, &raw mut status, 0_u64, 0_u64) == i64::from(sibling)
            && status == 43 << 8
            && getpid() == 1
            && syscall(72, 42_i32, 1_u64) == 1
            && test_exec_with_dirty_bss()
            && close(43) == 0
            && close(42) == 0
    }
}

fn test_exec_with_dirty_bss() -> bool {
    EXEC_BSS.store(19, Ordering::Relaxed);
    let mut status = 0;
    // SAFETY: The fork child inherits the argument data used by exec_probe.
    // The parent owns the wait status buffer until wait4 returns.
    unsafe {
        let pid = syscall(57);
        if pid == 0 {
            syscall(60, exec_probe(ptr::null_mut()));
            return false;
        }
        pid > 1
            && syscall(61, pid, &raw mut status, 0_u64, 0_u64) == pid
            && status == 43 << 8
            && EXEC_BSS.load(Ordering::Relaxed) == 19
    }
}

fn test_console_session(fd: i32) -> bool {
    // SAFETY: The child uses the inherited console descriptor and wait4 has writable status.
    unsafe {
        for _ in 0..2 {
            let child = syscall(57);
            if child == 0 {
                let denied = ioctl(fd, 0x540e, 0_u32) == -1 && *__errno_location() == 1;
                let pid = getpid();
                let passed = denied
                    && syscall(124, 0_i32) == 1
                    && syscall(112) == i64::from(pid)
                    && syscall(124, 0_i32) == i64::from(pid)
                    && syscall(124, pid) == i64::from(pid)
                    && syscall(124, 1_i32) == 1
                    && syscall(124, -1_i32) == -1
                    && *__errno_location() == 3
                    && ioctl(fd, 0x540e, 0_u32) == 0;
                syscall(231, i32::from(!passed));
                return false;
            }
            let mut status = -1_i32;
            if child < 0 || syscall(61, child, &raw mut status, 0_i32, 0_u64) != child || status != 0 {
                return false;
            }
        }
    }
    true
}

fn test_virtual_console() -> bool {
    let mut state = [0_u16; 3];
    let activate = [1_u32, 0, 0];
    // SAFETY: The console path is NUL-terminated and buffers match the Linux VT ABI.
    unsafe {
        let fd = open(c"/dev/tty0".as_ptr(), 2);
        fd >= 0
            && ioctl(fd, 0x5603, state.as_mut_ptr()) == 0
            && state == [1, 0, 3]
            && ioctl(fd, 0x560f, activate.as_ptr()) == 0
            && ioctl(fd, 0x5607, 1_u32) == 0
            && ioctl(fd, 0x5606, 2_u32) == -1
            && *__errno_location() == 6
            && test_console_session(fd)
            && close(fd) == 0
    }
}

fn test_console_devices() -> bool {
    let mut byte = 0;
    // SAFETY: Paths are static C strings and the I/O buffers contain one byte.
    unsafe {
        let console = open(c"/dev/tty1".as_ptr(), 2);
        let null = open(c"/dev/null".as_ptr(), 2);
        console >= 0
            && null >= 0
            && ioctl(console, 0x4b3a, 0_i32) == 0
            && ioctl(console, 0x4b45, 1_i32) == 0
            && ioctl(null, 0x4b3a, 0_i32) == -1
            && *__errno_location() == 25
            && read(null, &raw mut byte, 1) == 0
            && write(null, b"x".as_ptr(), 1) == 1
            && write(console, b"serial tty: PASS\n".as_ptr(), 17) == 17
            && close(console) == 0
            && close(null) == 0
    }
}

fn test_heap_and_writev() -> bool {
    let mut fds = [-1_i32; 2];
    let mut output = [0_u8; 3];
    #[repr(C)]
    struct IoVec {
        base: *const u8,
        len: usize,
    }
    let vectors = [
        IoVec {
            base: b"a".as_ptr(),
            len: 1,
        },
        IoVec {
            base: b"b".as_ptr(),
            len: 1,
        },
    ];
    let destination = output.as_mut_ptr();
    let read_vectors = [
        IoVec { base: destination, len: 1 },
        IoVec { base: destination.wrapping_add(1), len: 2 },
    ];
    let invalid = [
        IoVec { base: destination, len: 1 },
        IoVec { base: ptr::null(), len: 1 },
    ];
    // SAFETY: The kernel checks the requested heap range and all buffers live through I/O.
    unsafe {
        let base = syscall(12, 0_u64);
        if base <= 0 || syscall(12, base + 4096) != base + 4096 {
            return false;
        }
        let heap = ptr::with_exposed_provenance_mut::<u8>(usize::try_from(base).unwrap_or(0));
        heap.write_volatile(0x55);
        syscall(12, base) == base
            && syscall(12, base + 4096) == base + 4096
            && heap.read_volatile() == 0
            && syscall(12, base) == base
            && syscall(22, fds.as_mut_ptr()) == 0
            && syscall(20, fds[1], vectors.as_ptr(), vectors.len()) == 2
            && syscall(19, fds[0], invalid.as_ptr(), invalid.len()) == -1
            && *__errno_location() == 14
            && syscall(19, fds[0], read_vectors.as_ptr(), read_vectors.len()) == 2
            && &output == b"ab\0"
            && close(fds[0]) == 0
            && close(fds[1]) == 0
    }
}

fn test_poll_and_signals() -> bool {
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    let mut pipe = [-1_i32; 2];
    let ignore = [1_u64, 0, 0, 0];
    let mut old = [0_u64; 4];
    let mut mask = 0_u64;
    let requested = (1_u64 << 8) | (1_u64 << 11);
    // SAFETY: The buffers are live values matching the Linux x86-64 syscall structures.
    unsafe {
        if syscall(13, 13_i32, ignore.as_ptr(), old.as_mut_ptr(), 8_u64) != 0
            || syscall(13, 13_i32, 0_u64, old.as_mut_ptr(), 8_u64) != 0
            || old != ignore
            || syscall(14, 2_i32, &raw const requested, &raw mut mask, 8_u64) != 0
            || syscall(14, 2_i32, 0_u64, &raw mut mask, 8_u64) != 0
            || mask != 1_u64 << 11
            || syscall(22, pipe.as_mut_ptr()) != 0
        {
            return false;
        }
        let mut fd = PollFd {
            fd: pipe[0],
            events: 1,
            revents: 0,
        };
        let timeout = [0_i64, 1_000_000];
        syscall(271, &raw mut fd, 1_u64, timeout.as_ptr(), 0_u64, 8_u64) == 0
            && fd.revents == 0
            && write(pipe[1], b"z".as_ptr(), 1) == 1
            && close(pipe[1]) == 0
            && syscall(7, &raw mut fd, 1_u64, 0_i32) == 1
            && fd.revents == 0x11
            && close(pipe[0]) == 0
            && syscall(7, &raw mut fd, 1_u64, 0_i32) == 1
            && fd.revents == 0x20
            && test_immediate_ppoll_yields()
    }
}

fn test_signalfd() -> bool {
    let mut status = -1_i32;
    // SAFETY: wait4 receives space for a status word. Use a child so /init
    // keeps its existing signal mask and is never the target of SIGTERM.
    unsafe {
        let child = syscall(57);
        if child == 0 {
            let passed = verify_signal_descriptor() && verify_child_signal_descriptor();
            syscall(231, i32::from(!passed));
            return false;
        }
        child > 0 && syscall(61, child, &raw mut status, 0_i32, 0_usize) == child && status == 0
    }
}

fn verify_signal_descriptor() -> bool {
    let mask = 1_u64 << 14;
    let empty_mask = 0_u64;
    let mut event = [0_u8; 12];
    event[..4].copy_from_slice(&0x8000_0001_u32.to_ne_bytes());
    let mut ready = [0_u8; 12];
    let mut record = [0_u32; 32];
    // SAFETY: These buffers match the x86-64 kernel layouts for a signal
    // mask, packed epoll event, and signalfd_siginfo.
    unsafe {
        if syscall(14, 0_i32, &raw const mask, 0_usize, 8_usize) != 0 {
            return false;
        }
        let fd = syscall(289, -1_i32, &raw const mask, 8_usize, 0x80800_i32);
        let poller = syscall(291, 0_i32);
        let pid = getpid();
        if fd < 0
            || poller < 0
            || syscall(72, fd, 1_i32) != 1
            || syscall(72, fd, 3_i32) != 0x800
            || syscall(233, poller, 1_i32, fd, event.as_ptr()) != 0
            || syscall(0, fd, record.as_mut_ptr(), 128_usize) != -1
            || *__errno_location() != 11
            || syscall(282, fd, &raw const empty_mask, 8_usize) != fd
            || syscall(62, pid, 15_i32) != 0
            || syscall(232, poller, ready.as_mut_ptr(), 1_i32, 0_i32) != 0
            || syscall(282, fd, &raw const mask, 8_usize) != fd
        {
            return false;
        }
        for attempt in 0..2 {
            if (attempt != 0 && syscall(62, pid, 15_i32) != 0)
                || syscall(232, poller, ready.as_mut_ptr(), 1_i32, 0_i32) != 1
                || ready[..4] != 1_u32.to_ne_bytes()
                || syscall(0, fd, record.as_mut_ptr(), 127_usize) != -1
                || *__errno_location() != 22
                || syscall(0, fd, record.as_mut_ptr(), 128_usize) != 128
                || record[0] != 15
                || record[3] != pid.cast_unsigned()
                || i64::from(record[4]) != syscall(102)
                || syscall(232, poller, ready.as_mut_ptr(), 1_i32, 0_i32) != 0
            {
                return false;
            }
        }
        syscall(3, fd) == 0 && syscall(3, poller) == 0
    }
}

fn verify_child_signal_descriptor() -> bool {
    let mask = 1_u64 << 16;
    let mut info = [0_u32; 32];
    let mut status = -1_i32;
    // SAFETY: The blocked mask, wait status and signal record buffers match
    // the x86-64 syscall ABI. The grandchild terminates with a known status.
    unsafe {
        if syscall(14, 0_i32, &raw const mask, 0_usize, 8_usize) != 0 {
            return false;
        }
        let fd = syscall(289, -1_i32, &raw const mask, 8_usize, 0x800_i32);
        if fd < 0 {
            return false;
        }
        let pid = syscall(57);
        if pid == 0 {
            syscall(231, 42_i32);
            return false;
        }
        pid > 0
            && syscall(61, pid, &raw mut status, 0_i32, 0_usize) == pid
            && status == 42 << 8
            && syscall(0, fd, info.as_mut_ptr(), 128_usize) == 128
            && info[0] == 17
            && info[2] == 1
            && i64::from(info[3]) == pid
            && info[10] == 42
            && syscall(3, fd) == 0
    }
}

fn test_immediate_ppoll_yields() -> bool {
    let mut pipe = [-1_i32; 2];
    let mut status = -1_i32;
    let timeout = [0_i64; 2];
    // SAFETY: The pipe and wait buffers match the Linux syscall ABI.
    unsafe {
        if syscall(22, pipe.as_mut_ptr()) != 0 {
            return false;
        }
        // Only an empty pipe before fork guarantees a zero result. The
        // timer can run the child before the first post-fork poll.
        let mut fd = [pipe[0], 1_i32];
        if syscall(271, fd.as_mut_ptr(), 1_u64, timeout.as_ptr(), 0_u64, 8_u64) != 0 {
            return false;
        }
        let child = syscall(57);
        if child == 0 {
            let sent = write(pipe[1], b"p".as_ptr(), 1) == 1;
            syscall(231, i32::from(!sent));
            return false;
        }
        if child < 0 {
            return false;
        }
        let mut observed = false;
        for _ in 0..16 {
            if syscall(271, fd.as_mut_ptr(), 1_u64, timeout.as_ptr(), 0_u64, 8_u64) == 1 {
                observed = true;
                break;
            }
        }
        observed && fd[1] >> 16 == 1
            && syscall(61, child, &raw mut status, 0_i32, 0_u64) == child
            && status == 0
            && close(pipe[0]) == 0 && close(pipe[1]) == 0
    }
}

fn test_drm(enabled: bool) -> bool {
    let mut resources = [0_u64; 8];
    let mut identifiers = [0_u32; 3];
    let mut connector = [0_u64; 10];
    let mut mode = [0_u8; 68];
    // SAFETY: Every ioctl argument and nested pointer refers to a live
    // buffer with the corresponding Linux x86-64 DRM ABI size.
    unsafe {
        let fd = open(c"/dev/dri/card0".as_ptr(), 2);
        if !enabled {
            return fd < 0;
        }
        if fd < 0 || syscall(16, fd, 0xc040_64a0_u64, resources.as_mut_ptr()) != 0 {
            return false;
        }
        let width = resources[6] as u32;
        let height = resources[7] as u32;
        if resources[4..6] != [1 << 32, (1 << 32) | 1]
            || resources[6] >> 32 != u64::from(width) || resources[7] >> 32 != u64::from(height)
            || !(320..=4096).contains(&width) || !(200..=4096).contains(&height) {
            return false;
        }
        for (address, id) in resources[1..4].iter_mut().zip(&mut identifiers) {
            *address = u64::from_ne_bytes((&raw mut *id as usize).to_ne_bytes());
        }
        if syscall(16, fd, 0xc040_64a0_u64, resources.as_mut_ptr()) != 0 || identifiers != [1, 3, 2]
        {
            return false;
        }
        connector[6] = u64::from(identifiers[1]);
        if syscall(16, fd, 0xc050_64a7_u64, connector.as_mut_ptr()) != 0 || connector[4] != 1 {
            return false;
        }
        connector[5] = 0;
        connector[1] = u64::from_ne_bytes((mode.as_mut_ptr() as usize).to_ne_bytes());
        let mut encoder = [identifiers[2], 0, 0, 0, 0];
        let mut crtc = [0_u32; 26];
        crtc[3] = identifiers[0];
        let mut version = [0_u64; 8];
        let mut name = [0_u8; 5];
        version[2] = name.len() as u64;
        version[3] = name.as_mut_ptr() as u64;
        syscall(16, fd, 0xc050_64a7_u64, connector.as_mut_ptr()) == 0
            && u16::from_le_bytes([mode[4], mode[5]]) as u32 == width
            && u16::from_le_bytes([mode[14], mode[15]]) as u32 == height
            && core::str::from_utf8(&mode[36..]).ok()
                .and_then(|s| s.trim_end_matches('\0').split_once('x'))
                .is_some_and(|(w, h)| w.parse() == Ok(width) && h.parse() == Ok(height))
            && syscall(16, fd, 0xc014_64a6_u64, encoder.as_mut_ptr()) == 0
            && encoder == [identifiers[2], 5, identifiers[0], 1, 0]
            && syscall(16, fd, 0xc068_64a1_u64, crtc.as_mut_ptr()) == 0
            && (crtc[8] == 0 || (crtc[8] == 1 && crtc[9] == (width + 160) * (height + 45) * 60 / 1000))
            && syscall(16, fd, 0xc040_6400_u64, version.as_mut_ptr()) == 0
            && name == *b"hatos"
            && test_drm_caps(fd)
            && test_drm_plane(fd)
            && test_drm_sysfs()
            && syscall(16, fd, 0x641e_u64) == 0
            && test_drm_master(fd)
            && test_drm_buffer(fd, &identifiers, &mut crtc, width, height, &mode)
            && close(fd) == 0
            && test_drm_master_released()
    }
}

fn test_drm_master(fd: i32) -> bool {
    // SAFETY: These DRM ioctls take no pointer argument.
    unsafe {
        let other = open(c"/dev/dri/card0".as_ptr(), 2);
        let duplicate = syscall(32, fd) as i32;
        other >= 0
            && duplicate >= 0
            && syscall(16, duplicate, 0x641e_u64) == 0
            && close(duplicate) == 0
            && syscall(16, other, 0x641e_u64) == -1
            && syscall(16, fd, 0x641f_u64) == 0
            && syscall(16, other, 0x641e_u64) == 0
            && close(other) == 0
            && syscall(16, fd, 0x641e_u64) == 0
    }
}

fn test_drm_master_released() -> bool {
    // SAFETY: The DRM ioctl takes no pointer argument.
    unsafe {
        let fd = open(c"/dev/dri/card0".as_ptr(), 2);
        fd >= 0 && syscall(16, fd, 0x641e_u64) == 0 && close(fd) == 0
    }
}

fn test_drm_plane(fd: i32) -> bool {
    let mut resources = [0_u64; 2];
    let mut id = 0_u32;
    let mut formats = [0_u32; 2];
    let mut property = 0_u32;
    let mut value = 0_u64;
    // SAFETY: Each ioctl argument and nested pointer has the UAPI buffer size.
    unsafe {
        if syscall(16, fd, 0xc010_64b5_u64, resources.as_mut_ptr()) != 0
            || resources[1] != 0
            || syscall(16, fd, 0x4010_640d_u64, [2_u64, 1].as_ptr()) != 0
            || syscall(16, fd, 0xc010_64b5_u64, resources.as_mut_ptr()) != 0
            || resources[1] != 1
        {
            return false;
        }
        resources[0] = (&raw mut id) as u64;
        if syscall(16, fd, 0xc010_64b5_u64, resources.as_mut_ptr()) != 0 || id == 0 {
            return false;
        }
        let mut plane = [u64::from(id), 0, 2 << 32, formats.as_mut_ptr() as u64];
        let mut properties = [
            (&raw mut property) as u64,
            (&raw mut value) as u64,
            (u64::from(id) << 32) | 1,
            0xeeee_eeee,
        ];
        if syscall(16, fd, 0xc020_64b6_u64, plane.as_mut_ptr()) != 0
            || formats != [u32::from_le_bytes(*b"XR24"), u32::from_le_bytes(*b"AR24")]
            || syscall(16, fd, 0xc020_64b9_u64, properties.as_mut_ptr()) != 0
            || value != 1
        {
            return false;
        }
        let mut metadata = [0_u64; 8];
        metadata[2] = u64::from(property);
        syscall(16, fd, 0xc040_64aa_u64, metadata.as_mut_ptr()) == 0
            && metadata[3].to_le_bytes()[..4] == *b"type"
            && metadata[7] == (3 << 32) | 3
    }
}

fn test_drm_caps(fd: i32) -> bool {
    [(1_u64, 1), (3, 24), (4, 1), (5, 3), (0x10, 0)]
        .into_iter()
        .all(|(cap, expected)| {
            let mut query = [cap, u64::MAX];
            // SAFETY: The ioctl buffer has the two u64 fields of drm_get_cap.
            let result = unsafe { syscall(16, fd, 0xc010_640c_u64, query.as_mut_ptr()) };
            result == 0 && query[1] == expected
        })
}

fn test_drm_sysfs() -> bool {
    let mut bytes = [0_u8; 64];
    // SAFETY: The C strings are static and the read has a writable buffer.
    unsafe {
        let card = open(c"/sys/class/drm/card0/uevent".as_ptr(), 0);
        let alias = open(c"/sys/dev/char/226:0/dev".as_ptr(), 0);
        let pci = open(c"/sys/dev/char/226:0/device/../vendor".as_ptr(), 0);
        card >= 0
            && alias >= 0
            && pci >= 0
            && read(card, bytes.as_mut_ptr(), bytes.len()) == 54
            && bytes[..54] == *b"MAJOR=226\nMINOR=0\nDEVNAME=dri/card0\nDEVTYPE=drm_minor\n"
            && read(alias, bytes.as_mut_ptr(), bytes.len()) == 6
            && bytes[..6] == *b"226:0\n"
            && close(card) == 0
            && read(pci, bytes.as_mut_ptr(), bytes.len()) == 7
            && bytes[..7] == *b"0x1af4\n"
            && close(pci) == 0
            && close(alias) == 0
    }
}

fn test_prime_buffer(card: i32, handle: u32, length: usize) -> bool {
    let mut export = [handle, 0x80002, u32::MAX];
    // SAFETY: The ioctl arguments are live ABI buffers, and the mapping is
    // checked before writing into its first pixel.
    unsafe {
        if syscall(16, card, 0xc00c_642d_u64, export.as_mut_ptr()) != 0 {
            return false;
        }
        let fd = export[2] as i32;
        let another_card = open(c"/dev/dri/card0".as_ptr(), 2);
        let mut import = [0_u32, 0, export[2]];
        if fd < 0
            || another_card < 0
            || syscall(72, fd, 1_i32) != 1
            || syscall(8, fd, 0_u64, 2_i32) != length as i64
            || syscall(16, another_card, 0xc00c_642e_u64, import.as_mut_ptr()) != 0
            || import[0] == 0
            || close(another_card) != 0
        {
            return false;
        }
        let ptr = mmap(core::ptr::null_mut(), length, 3, 1, fd, 0);
        if ptr == usize::MAX as *mut _ || syscall(16, fd, 0x4008_6200_u64, &2_u64) != 0 {
            return false;
        }
        let alias = mmap(core::ptr::null_mut(), 4096, 3, 1, fd, 4096);
        if alias == usize::MAX as *mut _ || alias == ptr {
            return false;
        }
        ptr.cast::<u32>().write_volatile(0x0012_3456);
        alias.cast::<u32>().write_volatile(0x0065_4321);
        syscall(16, fd, 0x4008_6200_u64, &6_u64) == 0
            && close(fd) == 0
            && ptr.add(4096).cast::<u32>().read_volatile() == 0x0065_4321
            && syscall(11, ptr.add(4096), 4096_usize) == 0
            && alias.cast::<u32>().read_volatile() == 0x0065_4321
            && ptr.cast::<u32>().read_volatile() == 0x0012_3456
            && syscall(11, ptr, length) == 0
            && alias.cast::<u32>().read_volatile() == 0x0065_4321
            && syscall(11, alias, 4096_usize) == 0
    }
}

fn test_drm_buffer(fd: i32, ids: &[u32; 3], crtc: &mut [u32; 26], width: u32, height: u32, mode: &[u8; 68]) -> bool {
    let rows = height + 32;
    let length = ((width * rows * 4) as usize).next_multiple_of(4096);
    let mut create = [(u64::from(width) << 32) | u64::from(rows), 32, 0, 0];
    // SAFETY: The arguments use the x86-64 DRM ABI and the checked mmap
    // return value denotes the full writable buffer until munmap.
    unsafe {
        if syscall(16, fd, 0xc020_64b2_u64, create.as_mut_ptr()) != 0
            || create[3] != length as u64
            || create[2] >> 32 != u64::from(width * 4)
        {
            return false;
        }
        let handle = (create[2] & u64::from(u32::MAX)) as u32;
        if !test_prime_buffer(fd, handle, length) {
            return false;
        }
        let mut map = [u64::from(handle), 0];
        if syscall(16, fd, 0xc010_64b3_u64, map.as_mut_ptr()) != 0 || map[1] == 0 {
            return false;
        }
        let ptr = mmap(core::ptr::null_mut(), length, 3, 1, fd, map[1] as i64);
        if ptr == usize::MAX as *mut _ {
            return false;
        }
        let pixels = ptr.cast::<u32>();
        if pixels.read_volatile() != 0x0012_3456 {
            return false;
        }
        for y in 0..height {
            for x in 0..width {
                let color = if x < width / 2 { 0x0029_b353 } else { 0x00b2_3f91 };
                pixels.add((y * width + x) as usize).write(color);
            }
        }
        let mut fb = [0_u32; 26];
        fb[1..=5].copy_from_slice(&[width, height, u32::from_le_bytes(*b"AR24"), 0, handle]);
        fb[9] = width * 4;
        if syscall(16, fd, 0xc068_64b8_u64, fb.as_mut_ptr()) != 0 {
            return false;
        }
        let mut disabled = [0_u32; 26];
        disabled[3] = ids[0];
        if syscall(16, fd, 0xc068_64a2_u64, disabled.as_ptr()) != 0
            || syscall(16, fd, 0xc068_64a1_u64, disabled.as_mut_ptr()) != 0
            || disabled[8] != 0
        {
            return false;
        }
        let connector = (&raw const ids[1]) as u64;
        crtc[0] = connector as u32;
        crtc[1] = (connector >> 32) as u32;
        crtc[2] = 1;
        crtc[4] = fb[0];
        crtc[8] = 1;
        for (field, bytes) in crtc[9..].iter_mut().zip(mode.as_chunks::<4>().0) {
            *field = u32::from_ne_bytes(*bytes);
        }
        syscall(16, fd, 0xc068_64a2_u64, crtc.as_mut_ptr()) == 0
            && syscall(16, fd, 0xc068_64a1_u64, crtc.as_mut_ptr()) == 0
            && crtc[8] == 1 && crtc[9] == (width + 160) * (height + 45) * 60 / 1000
            && test_second_drm_buffer(fd, ids[0], fb[0], width, height)
            && syscall(16, fd, 0xc004_64b4_u64, &raw const handle) == 0
            && pixels.read_volatile() == 0x0029_b353
            && syscall(11, ptr, length) == 0
            && syscall(16, fd, 0xc004_64af_u64, fb.as_ptr()) == 0
    }
}

fn test_second_drm_buffer(fd: i32, crtc: u32, first: u32, width: u32, height: u32) -> bool {
    let mut create = [(u64::from(width) << 32) | u64::from(height), 32, 0, 0];
    // SAFETY: The ioctl arguments are accessible buffers with Linux ABI sizes.
    unsafe {
        if syscall(16, fd, 0xc020_64b2_u64, create.as_mut_ptr()) != 0 {
            return false;
        }
        let handle = create[2] as u32;
        let mut fb = [0_u32, width, height, width * 4, 32, 24, handle];
        if syscall(16, fd, 0xc01c_64ae_u64, fb.as_mut_ptr()) != 0 || fb[0] == first {
            return false;
        }
        let mut ids = [0_u32; 2];
        let mut resources = [ids.as_mut_ptr() as u64, 0, 0, 0, 2, 0, 0, 0];
        let flip_away = [(u64::from(fb[0]) << 32) | u64::from(crtc), 0, 0];
        let flip_back = [(u64::from(first) << 32) | u64::from(crtc), 1, 0x1234_5678];
        let mut event = [0_u64; 4];
        let mut poll = [fd, 1];
        syscall(16, fd, 0xc040_64a0_u64, resources.as_mut_ptr()) == 0
            && ids == [first, fb[0]]
            && syscall(16, fd, 0xc018_64b0_u64, flip_away.as_ptr()) == 0
            && syscall(16, fd, 0xc018_64b0_u64, flip_back.as_ptr()) == 0
            && syscall(16, fd, 0xc018_64b0_u64, flip_away.as_ptr()) == -1
            && syscall(7, poll.as_mut_ptr(), 1_u64, 0_i32) == 1
            && poll[1] == 0x10001
            && read(fd, event.as_mut_ptr().cast::<u8>(), 32) == 32
            && event[0] == (32 << 32) | 2
            && event[1] == 0x1234_5678
            && event[3] >> 32 == u64::from(crtc)
            && syscall(7, poll.as_mut_ptr(), 1_u64, 0_i32) == 0
            && syscall(16, fd, 0xc004_64af_u64, fb.as_ptr()) == 0
            && syscall(16, fd, 0xc004_64b4_u64, &raw const handle) == 0
    }
}

fn test_framebuffer() -> bool {
    let mut fixed = [0_u8; 80];
    let mut variable = [0_u32; 42];
    // SAFETY: The Linux fbdev buffers have the x86-64 ABI sizes. The checked
    // mapping contains at least one writable pixel.
    unsafe {
        let fb = open(c"/dev/fb0".as_ptr(), 2);
        let tty = open(c"/dev/tty1".as_ptr(), 2);
        if fb < 0
            || tty < 0
            || ioctl(tty, 0x4b3a, 1_i32) != 0
            || ioctl(tty, 0x4b45, 4_i32) != 0
            || ioctl(fb, 0x4602, fixed.as_mut_ptr()) != 0
            || ioctl(fb, 0x4600, variable.as_mut_ptr()) != 0
            || variable[0] == 0
            || variable[1] == 0
            || variable[6] != 32
            || variable[8..17] != [16, 8, 0, 8, 8, 0, 0, 8, 0]
        {
            return false;
        }
        let [a, b, c, d] = [fixed[24], fixed[25], fixed[26], fixed[27]];
        let length = u32::from_le_bytes([a, b, c, d]) as usize;
        if length < 4 {
            return false;
        }
        let base = mmap(ptr::null_mut(), length, 3, 1, fb, 0);
        if base.addr() == usize::MAX {
            return false;
        }
        let pixel = base.cast::<u32>();
        pixel.write_volatile(0x0011_2233);
        pixel.read_volatile() & 0x00ff_ffff == 0x0011_2233
            && syscall(11, base, length) == 0
            && ioctl(tty, 0x4b3a, 0_i32) == 0
            && close(tty) == 0
            && close(fb) == 0
    }
}

struct ConnectProbe {
    fd: i64,
    address: *const u8,
    len: usize,
}

extern "C" fn connect_probe(argument: *mut u8) -> i32 {
    // SAFETY: The parent keeps the context and address alive through vfork and exit.
    unsafe {
        let args = &*argument.cast::<ConnectProbe>();
        i32::from(syscall(42, args.fd, args.address, args.len) != 0)
    }
}

fn test_unix_socket_name(fd: i64, expected: &[u8]) -> bool {
    let mut address = [0_u8; 110];
    let mut length = 1_u32;
    // SAFETY: The writable buffer exceeds both requested address capacities.
    unsafe {
        if syscall(51, fd, address.as_mut_ptr(), &raw mut length) != 0
            || length as usize != expected.len()
            || address[0] != 1
        {
            return false;
        }
        length = address.len().try_into().unwrap();
        syscall(51, fd, address.as_mut_ptr(), &raw mut length) == 0
            && length as usize == expected.len()
            && address[..expected.len()] == *expected
    }
}

fn test_abstract_unix_listener() -> bool {
    // The name includes a second NUL and a non-UTF-8 byte, both significant.
    let address = b"\x01\0\0panel\0\xff";
    let mut message = 0_u8;
    // SAFETY: The socket address and one-byte I/O buffer are valid for the
    // exact lengths supplied to the kernel.
    unsafe {
        let listener = syscall(41, 1_u64, 1_u64, 0_u64);
        let client = syscall(41, 1_u64, 1_u64, 0_u64);
        let other = syscall(41, 1_u64, 1_u64, 0_u64);
        if listener < 0 || client < 0 || other < 0
            || syscall(49, listener, address.as_ptr(), address.len()) != 0
            || syscall(49, other, address.as_ptr(), address.len()) != -1
            || *__errno_location() != 98
            || syscall(50, listener, 1_u64) != 0
            || syscall(42, client, address.as_ptr(), address.len()) != 0
        {
            return false;
        }
        let server = syscall(43, listener, 0_u64, 0_u64);
        server >= 0
            && test_unix_socket_name(server, address)
            && syscall(3, listener) == 0
            && syscall(49, other, address.as_ptr(), address.len()) == 0
            && syscall(1, client, b"p".as_ptr(), 1_usize) == 1
            && syscall(0, server, &raw mut message, 1_usize) == 1
            && message == b'p'
            && syscall(3, other) == 0
            && syscall(3, client) == 0
            && syscall(3, server) == 0
    }
}

fn test_unix_listener() -> bool {
    let mut address = [0_u8; 110];
    address[0] = 1;
    let path = b"/run/wayland-test";
    address[2..2 + path.len()].copy_from_slice(path);
    let len = 3 + path.len();
    let mut received = [0_u8; 2];
    let mut peer_len = 1_u32;
    let mut peer = [0_u8; 2];
    let mut creds = [0_i32; 3];
    let mut cred_len = 12_u32;
    let mut stack = [0_u8; 16 * 1024];
    let mut status = -1_i32;
    // SAFETY: The socket address and syscall output buffers are correctly sized.
    unsafe {
        let listener = syscall(41, 1_u64, 0x801_u64, 0_u64);
        let client = syscall(41, 1_u64, 1_u64, 0_u64);
        let queued = syscall(41, 1_u64, 1_u64, 0_u64);
        if listener < 0
            || client < 0
            || queued < 0
            || syscall(49, listener, address.as_ptr(), len) != 0
            || !test_unix_socket_name(listener, &address[..len])
            || syscall(50, listener, 1_i32) != 0
            || syscall(43, listener, 0_u64, 0_u64) != -1
            || *__errno_location() != 11
        {
            return false;
        }
        let mut context = ConnectProbe {
            fd: client,
            address: address.as_ptr(),
            len,
        };
        let child = clone(
            connect_probe,
            stack.as_mut_ptr().add(stack.len()),
            0x4111,
            (&raw mut context).cast(),
        );
        if child <= 1
            || syscall(61, child, &raw mut status, 0_u64, 0_u64) != i64::from(child)
            || status != 0
            || syscall(42, queued, address.as_ptr(), len) != -1
            || *__errno_location() != 11
            || syscall(1, client, b"hi".as_ptr(), 2_u64) != 2
        {
            return false;
        }
        let server = syscall(
            288,
            listener,
            peer.as_mut_ptr(),
            &raw mut peer_len,
            0x80800_u64,
        );
        server >= 0
            && test_unix_socket_name(server, &address[..len])
            && test_unix_socket_name(client, &[1, 0])
            && peer_len == 2
            && peer[0] == 1
            && syscall(
                55,
                server,
                1_u64,
                17_u64,
                creds.as_mut_ptr(),
                &raw mut cred_len,
            ) == 0
            && cred_len == 12
            && creds == [child, 0, 0]
            && syscall(72, server, 1_u64) == 1
            && syscall(72, server, 3_u64) == 2050
            && syscall(0, server, received.as_mut_ptr(), received.len()) == 2
            && &received == b"hi"
            && syscall(42, queued, address.as_ptr(), len) == 0
            && syscall(3, listener) == 0
            && syscall(1, queued, b"x".as_ptr(), 1_u64) == -1
            && *__errno_location() == 32
            && syscall(3, queued) == 0
            && syscall(3, client) == 0
            && syscall(0, server, received.as_mut_ptr(), received.len()) == 0
            && syscall(3, server) == 0
    }
}

fn test_epoll() -> bool {
    let mut pipe = [-1_i32; 2];
    let mut event = [0_u8; 12];
    event[..4].copy_from_slice(&0x4000_0001_u32.to_le_bytes());
    event[4..].copy_from_slice(&0x1122_3344_5566_7788_u64.to_le_bytes());
    let mut output = [0_u8; 12];
    let timeout = [0_i64; 2];
    // SAFETY: The descriptor and packed x86-64 epoll buffers have the ABI sizes.
    unsafe {
        let epoll_fd = syscall(291, 0x80000_u64);
        if epoll_fd < 0
            || syscall(72, epoll_fd, 1_u64) != 1
            || syscall(22, pipe.as_mut_ptr()) != 0
            || syscall(233, epoll_fd, 1_u64, pipe[0], event.as_ptr()) != 0
            || syscall(
                441,
                epoll_fd,
                output.as_mut_ptr(),
                1_i32,
                timeout.as_ptr(),
                0_u64,
                0_u64,
            ) != 0
            || write(pipe[1], b"x".as_ptr(), 1) != 1
        {
            return false;
        }
        syscall(
            441,
            epoll_fd,
            output.as_mut_ptr(),
            1_i32,
            timeout.as_ptr(),
            0_u64,
            0_u64,
        ) == 1
            && output[..4] == 1_u32.to_le_bytes()
            && output[4..] == event[4..]
            && syscall(232, epoll_fd, output.as_mut_ptr(), 1_i32, 0_i32) == 0
            && syscall(233, epoll_fd, 3_u64, pipe[0], event.as_ptr()) == 0
            && syscall(232, epoll_fd, output.as_mut_ptr(), 1_i32, 0_i32) == 1
            && close(pipe[0]) == 0
            && syscall(232, epoll_fd, output.as_mut_ptr(), 1_i32, 0_i32) == 0
            && close(pipe[1]) == 0
            && syscall(3, epoll_fd) == 0
    }
}

fn test_nested_epoll_edges() -> bool {
    let mut event = [0_u8; 12];
    event[..4].copy_from_slice(&0x8000_0001_u32.to_le_bytes());
    let mut output = [0_u8; 12];
    let mut value = 0_u64;
    // SAFETY: The buffers have the x86-64 epoll and eventfd ABI sizes.
    unsafe {
        let inner = syscall(291, 0_u64);
        let outer = syscall(291, 0_u64);
        let counter = syscall(290, 0_u64, 0x800_u64);
        if inner < 0
            || outer < 0
            || counter < 0
            || syscall(233, outer, 1_u64, inner, event.as_ptr()) != 0
            || syscall(233, inner, 1_u64, counter, event.as_ptr()) != 0
        {
            return false;
        }
        // Writes separated by epoll waits each wake the watcher.
        // Read the counter only after the second notification.
        for _ in 0..2 {
            if syscall(1, counter, 1_u64.to_ne_bytes().as_ptr(), 8_usize) != 8
                || syscall(232, outer, output.as_mut_ptr(), 1_i32, 0_i32) != 1
                || syscall(232, inner, output.as_mut_ptr(), 1_i32, 0_i32) != 1
                || syscall(232, inner, output.as_mut_ptr(), 1_i32, 0_i32) != 0
            {
                return false;
            }
        }
        if syscall(0, counter, &raw mut value, 8_usize) != 8 || value != 2 {
            return false;
        }
        syscall(3, outer) == 0 && syscall(3, inner) == 0 && syscall(3, counter) == 0
    }
}

fn test_pipe_epollet_backpressure() -> bool {
    let mut fds = [-1_i32; 2];
    let mut write_ev = [0_u8; 12];
    write_ev[..4].copy_from_slice(&0x8000_0004_u32.to_le_bytes()); // EPOLLET | EPOLLOUT
    write_ev[4..].copy_from_slice(&1_u64.to_le_bytes());
    let mut read_ev = [0_u8; 12];
    read_ev[..4].copy_from_slice(&0x8000_0001_u32.to_le_bytes()); // EPOLLET | EPOLLIN
    read_ev[4..].copy_from_slice(&2_u64.to_le_bytes());
    let mut out = [0_u8; 24];
    let mut chunk = [0_u8; 4096];
    let mut recv = [0_u8; 4096];
    // SAFETY: All buffers match the Linux x86-64 pipe2 and packed epoll_event ABIs.
    unsafe {
        if syscall(293, fds.as_mut_ptr(), 0x80800_u64) != 0 {
            return false;
        }
        let [reader, writer] = fds;
        let epoll = syscall(291, 0_u64);
        if epoll < 0
            || syscall(233, epoll, 1_u64, writer, write_ev.as_ptr()) != 0
            || syscall(233, epoll, 1_u64, reader, read_ev.as_ptr()) != 0
        {
            return false;
        }
        // Initial edge fires EPOLLOUT once, then latches.
        if syscall(232, epoll, out.as_mut_ptr(), 2_i32, 0_i32) != 1
            || u32::from_le_bytes([out[0], out[1], out[2], out[3]]) & 4 == 0
            || u64::from_le_bytes([
                out[4], out[5], out[6], out[7], out[8], out[9], out[10], out[11],
            ]) != 1
            || syscall(232, epoll, out.as_mut_ptr(), 2_i32, 0_i32) != 0
        {
            return false;
        }
        // Fill the 64 KiB pipe until EAGAIN.
        let mut sent: usize = 0;
        let mut got: usize = 0;
        loop {
            for (i, b) in chunk.iter_mut().enumerate() {
                *b = ((sent + i).wrapping_mul(31).wrapping_add(7) & 0xff) as u8;
            }
            let n = write(writer, chunk.as_ptr(), chunk.len());
            if n > 0 {
                sent += n as usize;
                continue;
            }
            if n != -1 || *__errno_location() != 11 {
                return false;
            }
            break;
        }
        if sent < 65_536 {
            return false;
        }
        // Only the reader should report EPOLLIN; writer must not report EPOLLOUT while full.
        if syscall(232, epoll, out.as_mut_ptr(), 2_i32, 0_i32) != 1
            || u32::from_le_bytes([out[0], out[1], out[2], out[3]]) & 1 == 0
            || u64::from_le_bytes([
                out[4], out[5], out[6], out[7], out[8], out[9], out[10], out[11],
            ]) != 2
        {
            return false;
        }
        // Draining less than PIPE_BUF (2048 < 4096) leaves a 4096-byte write at EAGAIN and
        // must not re-fire EPOLLOUT yet (matching Linux pipe_poll).
        let partial = read(reader, recv.as_mut_ptr(), 2048);
        if partial != 2048 {
            return false;
        }
        for (i, &b) in recv[..2048].iter().enumerate() {
            if b != ((got + i).wrapping_mul(31).wrapping_add(7) & 0xff) as u8 {
                return false;
            }
        }
        got += 2048;
        if write(writer, chunk.as_ptr(), chunk.len()) != -1
            || *__errno_location() != 11
            || syscall(232, epoll, out.as_mut_ptr(), 2_i32, 0_i32) != 0
        {
            return false;
        }
        // Draining another 4096 bytes frees >= PIPE_BUF and must fire EPOLLOUT on writer.
        let more = read(reader, recv.as_mut_ptr(), 4096);
        if more != 4096 {
            return false;
        }
        for (i, &b) in recv.iter().enumerate() {
            if b != ((got + i).wrapping_mul(31).wrapping_add(7) & 0xff) as u8 {
                return false;
            }
        }
        got += 4096;
        if syscall(232, epoll, out.as_mut_ptr(), 2_i32, 0_i32) != 1
            || u32::from_le_bytes([out[0], out[1], out[2], out[3]]) & 4 == 0
            || u64::from_le_bytes([
                out[4], out[5], out[6], out[7], out[8], out[9], out[10], out[11],
            ]) != 1
        {
            return false;
        }
        // Stream past 192 KiB across repeated full-pipe EAGAIN and empty-pipe EAGAIN edges.
        let total = 192 * 1024;
        while got < total {
            while sent < total {
                let want = (total - sent).min(chunk.len());
                for (i, b) in chunk[..want].iter_mut().enumerate() {
                    *b = ((sent + i).wrapping_mul(31).wrapping_add(7) & 0xff) as u8;
                }
                let n = write(writer, chunk.as_ptr(), want);
                if n > 0 {
                    sent += n as usize;
                    continue;
                }
                if n != -1 || *__errno_location() != 11 {
                    return false;
                }
                break;
            }
            // Drain everything currently buffered until EAGAIN.
            loop {
                let n = read(reader, recv.as_mut_ptr(), recv.len());
                if n > 0 {
                    for (i, &b) in recv[..n as usize].iter().enumerate() {
                        if b != ((got + i).wrapping_mul(31).wrapping_add(7) & 0xff) as u8 {
                            return false;
                        }
                    }
                    got += n as usize;
                    continue;
                }
                if n != -1 || *__errno_location() != 11 {
                    return false;
                }
                break;
            }
            if sent < total {
                // After draining the pipe, EPOLLOUT must re-fire for the next batch.
                let ready = syscall(232, epoll, out.as_mut_ptr(), 2_i32, 0_i32);
                if ready != 1
                    || u32::from_le_bytes([out[0], out[1], out[2], out[3]]) & 4 == 0
                    || u64::from_le_bytes([
                        out[4], out[5], out[6], out[7], out[8], out[9], out[10], out[11],
                    ]) != 1
                {
                    return false;
                }
            }
        }
        // After draining to EAGAIN, a fresh write must re-fire EPOLLIN on the reader.
        if write(writer, b"z".as_ptr(), 1) != 1 {
            return false;
        }
        let mut saw_in = false;
        let ready = syscall(232, epoll, out.as_mut_ptr(), 2_i32, 0_i32);
        for idx in 0..ready.clamp(0, 2) as usize {
            let base = idx * 12;
            let ev = u32::from_le_bytes([out[base], out[base + 1], out[base + 2], out[base + 3]]);
            let data = u64::from_le_bytes([
                out[base + 4],
                out[base + 5],
                out[base + 6],
                out[base + 7],
                out[base + 8],
                out[base + 9],
                out[base + 10],
                out[base + 11],
            ]);
            if data == 2 && ev & 1 != 0 {
                saw_in = true;
            }
        }
        saw_in
            && read(reader, recv.as_mut_ptr(), 1) == 1
            && recv[0] == b'z'
            && close(writer) == 0
            && close(reader) == 0
            && test_datagram_epollet_backpressure(epoll)
            && syscall(3, epoll) == 0
    }
}

fn test_datagram_epollet_backpressure(epoll: i64) -> bool {
    let mut pair = [-1_i32; 2];
    let mut write_ev = [0_u8; 12];
    write_ev[..4].copy_from_slice(&0x8000_0004_u32.to_le_bytes()); // EPOLLET | EPOLLOUT
    write_ev[4..].copy_from_slice(&3_u64.to_le_bytes());
    let mut out = [0_u8; 12];
    let mut recv = [0_u8; 4];
    // SAFETY: All buffers match the Linux x86-64 socketpair and packed epoll_event ABIs.
    unsafe {
        // AF_UNIX (1), SOCK_SEQPACKET | SOCK_NONBLOCK | SOCK_CLOEXEC (5 | 0x80800)
        if syscall(53, 1_u64, 5_u64 | 0x80800_u64, 0_u64, pair.as_mut_ptr()) != 0 {
            return false;
        }
        let [sender, receiver] = pair;
        if syscall(233, epoll, 1_u64, sender, write_ev.as_ptr()) != 0
            || syscall(232, epoll, out.as_mut_ptr(), 1_i32, 0_i32) != 1
        {
            return false;
        }
        // Fill the 16-packet peer queue until EAGAIN.
        for _ in 0..16 {
            if write(sender, b"p".as_ptr(), 1) != 1 {
                return false;
            }
        }
        if write(sender, b"p".as_ptr(), 1) != -1
            || *__errno_location() != 11
            // While full, POLLOUT must be clear so EPOLLET does not spin.
            || syscall(232, epoll, out.as_mut_ptr(), 1_i32, 0_i32) != 0
            // Receiving one packet frees a slot and must rearm EPOLLOUT on the sender.
            || read(receiver, recv.as_mut_ptr(), recv.len()) != 1
            || recv[0] != b'p'
            || syscall(232, epoll, out.as_mut_ptr(), 1_i32, 0_i32) != 1
            || u32::from_le_bytes([out[0], out[1], out[2], out[3]]) & 4 == 0
            || u64::from_le_bytes([
                out[4], out[5], out[6], out[7], out[8], out[9], out[10], out[11],
            ]) != 3
            || write(sender, b"q".as_ptr(), 1) != 1
        {
            return false;
        }
        close(sender) == 0 && close(receiver) == 0
    }
}

fn test_notifications() -> bool {
    let mut event = [0_u8; 12];
    event[..4].copy_from_slice(&0x4000_001b_u32.to_le_bytes());
    let mut output = [0_u8; 12];
    let mut value = [0_u8; 8];
    let timer_spec = [0_i64, 0, 0, 1_000_000];
    // SAFETY: The buffers match the x86-64 epoll, counter and timer ABIs.
    unsafe {
        let epoll = syscall(291, 0_u64);
        let outer = syscall(291, 0_u64);
        let counter = syscall(290, 0_u64, 0x800_u64);
        let timer = syscall(283, 1_u64, 0x800_u64);
        if epoll < 0 || outer < 0 || counter < 0 || timer < 0 {
            return false;
        }
        syscall(233, outer, 1_u64, epoll, event.as_ptr()) == 0
            && syscall(233, epoll, 1_u64, outer, event.as_ptr()) == -1
            && *__errno_location() == 40
            && syscall(233, epoll, 1_u64, counter, event.as_ptr()) == 0
            && syscall(232, epoll, output.as_mut_ptr(), 1_i32, 0_i32) == 0
            && syscall(1, counter, 7_u64.to_ne_bytes().as_ptr(), 8_usize) == 8
            && syscall(232, outer, output.as_mut_ptr(), 1_i32, 100_i32) == 1
            && syscall(232, epoll, output.as_mut_ptr(), 1_i32, 0_i32) == 1
            && syscall(232, outer, output.as_mut_ptr(), 1_i32, 0_i32) == 0
            && syscall(0, counter, value.as_mut_ptr(), value.len()) == 8
            && u64::from_ne_bytes(value) == 7
            && syscall(0, counter, value.as_mut_ptr(), value.len()) == -1
            && *__errno_location() == 11
            && syscall(233, epoll, 1_u64, timer, event.as_ptr()) == 0
            && syscall(286, timer, 0_u64, timer_spec.as_ptr(), 0_u64) == 0
            && syscall(232, epoll, output.as_mut_ptr(), 1_i32, 100_i32) == 1
            && syscall(0, timer, value.as_mut_ptr(), value.len()) == 8
            && u64::from_ne_bytes(value) == 1
            && syscall(3, counter) == 0
            && syscall(3, timer) == 0
            && syscall(3, epoll) == 0
            && syscall(3, outer) == 0
    }
}

struct ThreadProof {
    process: i32,
    fd: i32,
    seen: AtomicI32,
}

extern "C" fn thread_proof(argument: *mut u8) -> *mut u8 {
    // SAFETY: test_threads keeps the shared context alive until join succeeds.
    let proof = unsafe { &*argument.cast::<ThreadProof>() };
    // SAFETY: These getpid/gettid calls take no arguments. The pipe write uses a valid byte.
    unsafe {
        if getpid() == proof.process
            && syscall(186) != i64::from(proof.process)
            && write(proof.fd, b"x".as_ptr(), 1) == 1
        {
            proof.seen.store(42, Ordering::Release);
            let _ = syscall(
                202,
                proof.seen.as_ptr(),
                138_u64,
                1_u64,
                0_u64,
                0_u64,
                1_u64,
            );
        }
    }
    ptr::null_mut()
}

fn test_threads() -> bool {
    let mut mutex = 0_u32;
    // SAFETY: The aligned futex word lives through the capability probe.
    unsafe {
        if syscall(202, &raw mut mutex, 6_u64, 0_u64, 0_u64, 0_u64, 0_u64) != -1
            || *__errno_location() != 95
            || mutex != 0
        {
            return false;
        }
    }
    let mut pipe = [-1_i32; 2];
    let mut mask = 0_u64;
    let mut thread = 0_usize;
    let mut byte = 0_u8;
    // SAFETY: The pipe storage and thread arguments remain valid through join.
    unsafe {
        if syscall(22, pipe.as_mut_ptr()) != 0
            || syscall(204, 0_u64, 8_u64, &raw mut mask) != 8
            || mask.count_ones() < 4 || mask.trailing_ones() != mask.count_ones()
        {
            return false;
        }
        let mut proof = ThreadProof {
            process: getpid(),
            fd: pipe[1],
            seen: AtomicI32::new(0),
        };
        pthread_create(
            &raw mut thread,
            ptr::null(),
            thread_proof,
            (&raw mut proof).cast(),
        ) == 0
            && syscall(
                202,
                proof.seen.as_ptr(),
                137_u64,
                0_u64,
                0_u64,
                0_u64,
                1_u64,
            ) == 0
            && pthread_join(thread, ptr::null_mut()) == 0
            && proof.seen.load(Ordering::Acquire) == 42
            && read(pipe[0], &raw mut byte, 1) == 1
            && byte == b'x'
            && close(pipe[0]) == 0
            && close(pipe[1]) == 0
    }
}

fn test_parallel_threads() -> bool {
    let marker = b"HATOS x86 parallel pthreads: PASS\n";
    // SAFETY: The static marker is readable for its complete length.
    smp::measure(4) == Some(4)
        && unsafe { write(1, marker.as_ptr(), marker.len()) == marker.len() as isize }
}

extern "C" fn thread_group_proof(argument: *mut u8) -> *mut u8 {
    // SAFETY: The caller keeps this atomic alive until the thread joins.
    let group = unsafe { &*argument.cast::<AtomicI32>() };
    while group.load(Ordering::Acquire) == -1 {
        // SAFETY: group is a live, aligned futex word.
        unsafe { syscall(202, group.as_ptr(), 128_u64, u64::from(u32::MAX), 0_u64, 0_u64, 0_u64) };
    }
    // SAFETY: getegid takes no arguments and returns the current effective GID.
    let effective = unsafe { syscall(108) };
    group.store(i32::try_from(effective).unwrap_or(-2), Ordering::Release);
    ptr::null_mut()
}

fn test_thread_credentials() -> bool {
    let mut group = AtomicI32::new(-1);
    let mut thread = 0_usize;
    // SAFETY: The argument and thread storage remain live through pthread_join.
    unsafe {
        if pthread_create(&raw mut thread, ptr::null(), thread_group_proof, (&raw mut group).cast()) != 0 {
            return false;
        }
        syscall(24);
        let changed = setegid(1001) == 0;
        group.store(0, Ordering::Release);
        syscall(202, group.as_ptr(), 129_u64, 1_u64, 0_u64, 0_u64, 0_u64);
        let joined = pthread_join(thread, ptr::null_mut()) == 0;
        let restored = setegid(0) == 0;
        changed && joined && restored && group.load(Ordering::Acquire) == 1001
    }
}

extern "C" fn mark_scheduled(argument: *mut u8) -> *mut u8 {
    // SAFETY: The caller keeps the atomic flag alive through the join.
    unsafe { &*argument.cast::<AtomicI32>() }.store(1, Ordering::Release);
    ptr::null_mut()
}

fn test_clock_polling_yields() -> bool {
    let mut ran = AtomicI32::new(0);
    let mut thread = 0_usize;
    let mut time = [0_i64; 2];
    // SAFETY: The flag and timespec remain live for the child and clock calls.
    unsafe {
        if pthread_create(&raw mut thread, ptr::null(), mark_scheduled, (&raw mut ran).cast()) != 0 {
            return false;
        }
        let clocks_ok = (0..128).all(|_| syscall(228, 1_u64, &raw mut time) == 0);
        let ran_during_poll = ran.load(Ordering::Acquire) == 1;
        pthread_join(thread, ptr::null_mut()) == 0 && clocks_ok && ran_during_poll
    }
}

extern "C" fn requeue_waiter(argument: *mut u8) -> *mut u8 {
    // SAFETY: The caller holds the aligned source word through the join.
    let source = unsafe { &*argument.cast::<AtomicI32>() };
    let timeout = [2_i64, 0];
    // SAFETY: The futex word and relative timeout are live through the wait.
    let result = unsafe { syscall(202, source.as_ptr(), 128_u64, 0_u64, &raw const timeout, 0_u64, 0_u64) };
    source.store(if result == 0 { 1 } else { -1 }, Ordering::Release);
    ptr::null_mut()
}

fn test_futex_requeue(operation: u64) -> bool {
    let mut source = AtomicI32::new(0);
    let destination = AtomicI32::new(0);
    let mut thread = 0_usize;
    // SAFETY: Both aligned words and the thread handle remain live through the join.
    unsafe {
        if pthread_create(&raw mut thread, ptr::null(), requeue_waiter, (&raw mut source).cast()) != 0 {
            return false;
        }
        let mut moved;
        loop {
            syscall(24);
            moved = syscall(202, source.as_ptr(), operation, 0_u64, 1_u64, destination.as_ptr(), 0_u64);
            if moved != 0 || source.load(Ordering::Acquire) != 0 {
                break;
            }
        }
        let old_wake = syscall(202, source.as_ptr(), 129_u64, 1_u64, 0_u64, 0_u64, 0_u64);
        let new_wake = syscall(202, destination.as_ptr(), 129_u64, 1_u64, 0_u64, 0_u64, 0_u64);
        pthread_join(thread, ptr::null_mut()) == 0
            && moved == 1
            && old_wake == 0
            && new_wake == 1
            && source.load(Ordering::Acquire) == 1
    }
}

extern "C" fn parked_thread(gate: *mut u8) -> *mut u8 {
    // SAFETY: The fixture joins every started thread before releasing the gate storage.
    let gate = unsafe { &*gate.cast::<AtomicI32>() };
    while gate.load(Ordering::Acquire) == 0 {
        // SAFETY: gate is a live, aligned futex word.
        unsafe { syscall(202, gate.as_ptr(), 128_u64, 0_u64, 0_u64, 0_u64, 0_u64) };
    }
    ptr::null_mut()
}

extern "C" fn trivial_child(_: *mut u8) -> i32 {
    17
}

fn test_spawn_with_threads() -> bool {
    let mut gate = AtomicI32::new(0);
    let mut threads = [0_usize; 40];
    let mut stack = [0_u8; 8192];
    let mut started = 0;
    // SAFETY: Thread storage, child stack and futex live through all joins and waits.
    unsafe {
        for thread in &mut threads {
            if pthread_create(thread, ptr::null(), parked_thread, (&raw mut gate).cast()) != 0 {
                break;
            }
            started += 1;
        }
        let pid = if started == threads.len() {
            clone(
                trivial_child,
                stack.as_mut_ptr().add(stack.len()),
                0x4111,
                ptr::null_mut(),
            )
        } else {
            -1
        };
        let mut status = 0_i32;
        let passed = pid > 1
            && syscall(61, pid, &raw mut status, 0_u64, 0_u64) == i64::from(pid)
            && status == 17 << 8;
        gate.store(1, Ordering::Release);
        syscall(
            202,
            gate.as_ptr(),
            129_u64,
            u64::from(u32::MAX),
            0_u64,
            0_u64,
            0_u64,
        );
        let mut joined = true;
        for thread in &threads[..started] {
            joined &= pthread_join(*thread, ptr::null_mut()) == 0;
        }
        passed && joined
    }
}

/// `mremap` shrinks in place, moves (with its data), and moves onto a fixed address. `madvise`
/// `MADV_DONTNEED` zeroes the range, and refused arguments fail with EINVAL.
fn test_mremap_madvise() -> bool {
    const PAGE: usize = 4096;
    const READ_WRITE: i32 = 3;
    const PRIVATE_ANONYMOUS: i32 = 0x22;
    const MREMAP_MAYMOVE: i64 = 1;
    const MREMAP_FIXED: i64 = 2;
    const MREMAP_DONTUNMAP: i64 = 4;
    const MADV_DONTNEED: i64 = 4;
    const MADV_BOGUS: i64 = 99;
    const EINVAL: i32 = 22;
    // SAFETY: Every address is a mapping this test made and still owns. The syscalls read
    // and write only those mappings, and the pointers are used only where a call returned them.
    unsafe {
        let first = mmap(ptr::null_mut(), 4 * PAGE, READ_WRITE, PRIVATE_ANONYMOUS, -1, 0);
        if first as isize == -1 {
            return false;
        }
        *first = 0x5a;
        // Shrinking keeps the start of the mapping and its data.
        let shrunk = syscall(25, first as i64, 4 * PAGE as i64, 2 * PAGE as i64, 0_i64, 0_i64, 0_i64);
        if shrunk != first as i64 || *first != 0x5a {
            return false;
        }
        // Growing with MAYMOVE keeps the data whether the mapping stays or moves.
        let grown = syscall(25, first as i64, 2 * PAGE as i64, 6 * PAGE as i64, MREMAP_MAYMOVE, 0_i64, 0_i64);
        if grown <= 0 || *(grown as *const u8) != 0x5a {
            return false;
        }
        // MREMAP_FIXED moves the mapping onto another one, which it replaces.
        let other = mmap(ptr::null_mut(), 6 * PAGE, READ_WRITE, PRIVATE_ANONYMOUS, -1, 0);
        if other as isize == -1 {
            return false;
        }
        let moved = syscall(
            25,
            grown,
            6 * PAGE as i64,
            6 * PAGE as i64,
            MREMAP_MAYMOVE | MREMAP_FIXED,
            other as i64,
            0_i64,
        );
        if moved != other as i64 || *other != 0x5a {
            return false;
        }
        // MADV_DONTNEED returns the frames, so the range reads as zeros afterwards.
        if syscall(28, other as i64, 6 * PAGE as i64, MADV_DONTNEED, 0_i64, 0_i64, 0_i64) != 0
            || *other != 0
        {
            return false;
        }
        // Refused arguments: unknown advice and MREMAP_DONTUNMAP. The libc syscall wrapper
        // reports the kernel's -EINVAL as -1 with errno set.
        let advice = syscall(28, other as i64, PAGE as i64, MADV_BOGUS, 0_i64, 0_i64, 0_i64);
        let advice_errno = *__errno_location();
        let remap = syscall(
            25,
            other as i64,
            6 * PAGE as i64,
            6 * PAGE as i64,
            MREMAP_MAYMOVE | MREMAP_DONTUNMAP,
            0_i64,
            0_i64,
        );
        let remap_errno = *__errno_location();
        advice == -1 && advice_errno == EINVAL && remap == -1 && remap_errno == EINVAL
    }
}

fn test_private_file_mapping() -> bool {
    let mut original = [0_u8; 4];
    // SAFETY: The C path is terminated. The test accesses only four bytes
    // after mmap succeeds and writes only after mprotect grants write access.
    unsafe {
        let file = open(c"/exec-child".as_ptr(), 0);
        if file < 0 {
            return false;
        }
        let snapshot = mmap(ptr::null_mut(), 4096, 1, 1, file, 0);
        if snapshot.addr() == usize::MAX
            || snapshot.cast::<[u8; 4]>().read() != *b"\x7fELF"
            || syscall(11, snapshot, 4096_usize) != 0
        {
            return false;
        }
        let page = mmap(ptr::null_mut(), 4096, 1, 0x1802, file, 0);
        if page.addr() == usize::MAX {
            return false;
        }
        if page.cast::<[u8; 4]>().read() != *b"\x7fELF" {
            return false;
        }
        if syscall(10, page, 4096_usize, 3_u64) != 0 {
            return false;
        }
        page.write_volatile(b'X');
        if mmap(page, 4096, 1, 0x12, -1, 0).addr() != usize::MAX
            || page.read_volatile() != b'X'
            || read(file, original.as_mut_ptr(), original.len()) != 4
            || original != *b"\x7fELF"
            || close(file) != 0
            || syscall(11, page, 4096_usize) != 0
        {
            return false;
        }
        let reused = mmap(ptr::null_mut(), 4096, 3, 0x4022, -1, 0);
        reused == page && reused.read_volatile() == 0 && syscall(11, reused, 4096_usize) == 0
    }
}

fn test_memfd() -> bool {
    let mut received = [0_u8; 4];
    // SAFETY: The syscall's name is NUL-terminated and the data buffers have
    // the lengths supplied to positioned I/O.
    unsafe {
        let fd = syscall(319, c"wayland-pool".as_ptr(), 1_u64);
        fd >= 0
            && syscall(72, fd, 1_u64) == 1
            && syscall(77, fd, 4096_u64) == 0
            && syscall(18, fd, b"pool".as_ptr(), 4_usize, 128_u64) == 4
            && syscall(17, fd, received.as_mut_ptr(), 4_usize, 128_u64) == 4
            && received == *b"pool"
            && syscall(72, fd, 1034_u64) == 1
            && syscall(3, fd) == 0
            && test_memfd_seals()
            && test_memfd_growth()
            && (!cfg!(hatos_desktop_memory) || test_desktop_shared_aperture())
    }
}

fn test_memfd_growth() -> bool {
    const PAGE: usize = 4096;
    // SAFETY: Both mappings are checked before use, and each access stays
    // within the corresponding mapping.
    unsafe {
        let fd = syscall(319, c"growing-wayland-pool".as_ptr(), 0_u64);
        if fd < 0 || syscall(77, fd, PAGE) != 0 {
            return false;
        }
        let original = mmap(ptr::null_mut(), PAGE, 3, 1, fd as i32, 0);
        if original.addr() == usize::MAX {
            return false;
        }
        original.write_volatile(41);
        if syscall(77, fd, 2 * PAGE) != 0 || original.read_volatile() != 41 {
            return false;
        }
        let grown = mmap(ptr::null_mut(), 2 * PAGE, 3, 1, fd as i32, 0);
        if grown.addr() == usize::MAX || grown.read_volatile() != 41 {
            return false;
        }
        grown.write_volatile(42);
        original.read_volatile() == 42
            && grown.add(PAGE).read_volatile() == 0
            && syscall(11, original, PAGE) == 0
            && syscall(11, grown, 2 * PAGE) == 0
            && syscall(3, fd) == 0
    }
}

fn test_desktop_shared_aperture() -> bool {
    const AUDIO_POOL_BYTES: usize = 64 * 1024 * 1024;
    // SAFETY: The file sizes cover both mappings. Neither address is accessed
    // unless mmap returned a valid writable mapping.
    unsafe {
        let fd = syscall(319, c"audio-pool".as_ptr(), 0_u64);
        if fd < 0 || syscall(77, fd, AUDIO_POOL_BYTES) != 0 {
            return false;
        }
        let first = mmap(ptr::null_mut(), 4096, 1, 1, fd as i32, 0);
        let audio = mmap(ptr::null_mut(), AUDIO_POOL_BYTES, 3, 0x4001, fd as i32, 0);
        first.addr() != usize::MAX
            && audio.addr() != usize::MAX
            && syscall(11, audio, AUDIO_POOL_BYTES) == 0
            && syscall(11, first, 4096_usize) == 0
            && syscall(3, fd) == 0
    }
}

fn test_memfd_seals() -> bool {
    let mut keymap = [0_u8; 4];
    // SAFETY: The syscall name is static and pointers denote checked
    // mappings or stack buffers of the specified sizes.
    unsafe {
        let fd = syscall(319, c"keymap".as_ptr(), 3_u64);
        if fd < 0 || syscall(77, fd, 4096_u64) != 0 {
            return false;
        }
        let writable = mmap(core::ptr::null_mut(), 4096, 3, 0x4001, fd as i32, 0);
        if writable == usize::MAX as *mut _ {
            return false;
        }
        writable.cast::<[u8; 4]>().write(*b"keys");
        if syscall(17, fd, keymap.as_mut_ptr(), 4_usize, 0_u64) != 4
            || keymap != *b"keys"
            || syscall(72, fd, 1033_u64, 8_u64) != -1
            || syscall(11, writable, 4096_usize) != 0
        {
            return false;
        }
        let readonly = mmap(core::ptr::null_mut(), 4096, 1, 1, fd as i32, 0);
        readonly != usize::MAX as *mut _
            && syscall(72, fd, 1033_u64, 15_u64) == 0
            && syscall(72, fd, 1034_u64) == 15
            && syscall(77, fd, 2048_u64) == -1
            && syscall(77, fd, 8192_u64) == -1
            && syscall(18, fd, b"no".as_ptr(), 2_usize, 0_u64) == -1
            && mmap(core::ptr::null_mut(), 4096, 3, 1, fd as i32, 0) == usize::MAX as *mut _
            && syscall(3, fd) == 0
            && readonly.cast::<[u8; 4]>().read_volatile() == *b"keys"
            && syscall(11, readonly, 4096_usize) == 0
    }
}

fn test_uevent_monitor() -> bool {
    let address = [16_u32, 0, 2];
    let mut bound = [0_u32; 3];
    let mut length = size_of_val(&bound) as u32;
    let pass_credentials = 1_u32;
    // SAFETY: The socket calls use a complete sockaddr_nl and option word.
    unsafe {
        let fd = syscall(41, 16_u64, 0x80802_u64, 15_u64);
        fd >= 0
            && syscall(54, fd, 1_u64, 16_u64, &raw const pass_credentials, 4_u64) == 0
            && syscall(49, fd, address.as_ptr(), size_of_val(&address)) == 0
            && syscall(51, fd, bound.as_mut_ptr(), &raw mut length) == 0
            && length == 12
            && bound == [16, u32::try_from(getpid()).unwrap_or(0), 2]
            && syscall(3, fd) == 0
    }
}

fn test_inotify() -> bool {
    let mut bytes = [0_u8; 80];
    let mut trigger = [0_u8; 12];
    let mut ready = [0_u8; 12];
    trigger[..4].copy_from_slice(&0x8000_0001_u32.to_ne_bytes());
    // SAFETY: The C strings are terminated, and the read buffer is writable.
    unsafe {
        let watch_fd = syscall(294, 0x80800_u64);
        let epoll = syscall(291, 0_u64);
        if watch_fd < 0 || epoll < 0 || syscall(233, epoll, 1_u64, watch_fd, trigger.as_ptr()) != 0
        {
            return false;
        }
        let watch = syscall(254, watch_fd, c"/".as_ptr(), 0x1c0_u64);
        let file = syscall(2, c"/watch-proof".as_ptr(), 0x41_u64, 0o600_u64);
        let moved = syscall(254, watch_fd, c"/watch-proof".as_ptr(), 0x800_u64);
        watch >= 0
            && moved >= 0
            && file >= 0
            && syscall(232, epoll, ready.as_mut_ptr(), 1_i32, 0_i32) == 1
            && syscall(232, epoll, ready.as_mut_ptr(), 1_i32, 0_i32) == 0
            && syscall(0, watch_fd, bytes.as_mut_ptr(), bytes.len()) == 28
            && bytes[..4] == i32::try_from(watch).unwrap_or(-1).to_ne_bytes()
            && bytes[4..8] == 0x100_u32.to_ne_bytes()
            && &bytes[16..28] == b"watch-proof\0"
            && syscall(82, c"/watch-proof".as_ptr(), c"/watch-next".as_ptr()) == 0
            && syscall(232, epoll, ready.as_mut_ptr(), 1_i32, 0_i32) == 1
            && syscall(0, watch_fd, bytes.as_mut_ptr(), bytes.len()) == 72
            && bytes[4..8] == 0x40_u32.to_ne_bytes()
            && bytes[8..12] != [0; 4]
            && &bytes[16..28] == b"watch-proof\0"
            && bytes[32..36] == 0x80_u32.to_ne_bytes()
            && bytes[36..40] == bytes[8..12]
            && &bytes[44..56] == b"watch-next\0\0"
            && bytes[56..60] == i32::try_from(moved).unwrap_or(-1).to_ne_bytes()
            && bytes[60..64] == 0x800_u32.to_ne_bytes()
            && bytes[64..72] == [0; 8]
            && syscall(255, watch_fd, watch) == 0
            && syscall(232, epoll, ready.as_mut_ptr(), 1_i32, 0_i32) == 1
            && syscall(0, watch_fd, bytes.as_mut_ptr(), bytes.len()) == 16
            && bytes[4..8] == 0x8000_u32.to_ne_bytes()
            && syscall(3, file) == 0
            && syscall(3, watch_fd) == 0
            && syscall(3, epoll) == 0
            && syscall(87, c"/watch-next".as_ptr()) == 0
    }
}

fn test_random() -> bool {
    let mut first = [0_u8; 17];
    let mut second = [0_u8; 17];
    // SAFETY: The buffers are writable for the passed lengths.
    unsafe {
        syscall(318, first.as_mut_ptr(), first.len(), 0_u64) == 17
            && syscall(318, second.as_mut_ptr(), second.len(), 1_u64) == 17
            && first != second
            && syscall(318, first.as_mut_ptr(), first.len(), 8_u64) == -1
            && *__errno_location() == 22
            && syscall(318, 0_u64, 1_u64, 0_u64) == -1
            && *__errno_location() == 14
    }
}

extern "C" fn grandchild(argument: *mut u8) -> i32 {
    // SAFETY: The argument points to the caller's live PID in the shared vfork image.
    let parent = unsafe { argument.cast::<i32>().read() };
    // SAFETY: getppid takes no arguments.
    if unsafe { syscall(110) } == i64::from(parent) {
        41
    } else {
        1
    }
}

fn test_grandchild() -> bool {
    let mut stack = [0_u8; 16 * 1024];
    let mut status = 0_i32;
    // SAFETY: The caller's stack, argument and wait status remain live through vfork and wait.
    unsafe {
        let mut parent = getpid();
        let pid = clone(
            grandchild,
            stack.as_mut_ptr().add(stack.len()),
            0x4111,
            (&raw mut parent).cast(),
        );
        pid > parent
            && syscall(61, -1_i32, &raw mut status, 0_u64, 0_u64) == i64::from(pid)
            && status == 41 << 8
            && syscall(61, -1_i32, &raw mut status, 1_u64, 0_u64) == -1
            && *__errno_location() == 10
    }
}

fn test_recvmsg_edge() -> bool {
    let mut pair = [-1_i32; 2];
    let mut event = [0_u8; 12];
    event[..4].copy_from_slice(&0x8000_0001_u32.to_le_bytes());
    let mut byte = 0_u8;
    let vector = [(&raw mut byte).addr(), 1];
    let mut message = [0_usize, 0, vector.as_ptr().addr(), 1, 0, 0, 0];
    // SAFETY: The buffers match Linux's msghdr, iovec, and packed epoll_event.
    unsafe {
        if syscall(53, 1_i32, 0x801_i32, 0_i32, pair.as_mut_ptr()) != 0 {
            return false;
        }
        let [sender, reader] = pair;
        let epoll = syscall(291, 0_i32);
        if epoll < 0 || syscall(233, epoll, 1_i32, reader, event.as_ptr()) != 0 {
            return false;
        }
        for value in [b'a', b'b'] {
            if write(sender, &raw const value, 1) != 1
                || syscall(232, epoll, event.as_mut_ptr(), 1_i32, 0_i32) != 1
                || syscall(47, reader, message.as_mut_ptr(), 0_i32) != 1
                || byte != value
            {
                return false;
            }
        }
        close(sender) == 0 && close(reader) == 0 && syscall(3, epoll) == 0
    }
}

fn test_send_credentials() -> bool {
    let mut pair = [-1_i32; 2];
    let vector = [b"x".as_ptr().addr(), 1];
    let mut received = 0;
    // SAFETY: The aligned control, message, iovec and receive buffers match the x86 ABI.
    unsafe {
        if syscall(53, 1_i32, 0x801_i32, 0_i32, pair.as_mut_ptr()) != 0 {
            return false;
        }
        let pid = u64::try_from(getpid()).unwrap_or(0);
        let [sender, receiver] = pair;
        let send_as = |uid: u64| {
            let control = [28_u64, 1 | 2 << 32, pid | uid << 32, 0];
            let message = [0_usize, 0, vector.as_ptr().addr(), 1, control.as_ptr().addr(), 32, 0];
            syscall(46, sender, message.as_ptr(), 0_i32)
        };
        send_as(1001) == -1
            && *__errno_location() == 1
            && read(receiver, &raw mut received, 1) == -1
            && *__errno_location() == 11
            && send_as(0) == 1
            && read(receiver, &raw mut received, 1) == 1
            && received == b'x'
            && close(sender) == 0
            && close(receiver) == 0
    }
}

fn test_socket_messages() -> bool {
    // SAFETY: The paths and descriptor name are NUL-terminated, and the
    // positioned write reads four bytes from static memory.
    unsafe {
        let regular = open(c"/exec-child".as_ptr(), 0);
        if !test_socket_file(regular, 1) || !test_socket_file(open(c"/exec-child".as_ptr(), 0), 5) {
            return false;
        }
        let anonymous = syscall(319, c"wayland-transfer".as_ptr(), 2_u64) as i32;
        anonymous >= 0
            && syscall(1, anonymous, b"\x7fELF".as_ptr(), 4_usize) == 4
            && syscall(8, anonymous, 0_u64, 0_u64) == 0
            && syscall(72, anonymous, 1033_u64, 15_u64) == 0
            && test_socket_file(anonymous, 1)
            && test_socket_and_pipe_rights()
    }
}

fn test_socket_and_pipe_rights() -> bool {
    let address = b"\x01\0\0panel-rights";
    let mut channel = [-1_i32; 2];
    let mut pipe = [-1_i32; 2];
    let mut endpoint = [-1_i32; 2];
    let mut byte = 0_u8;
    let mut incoming = [0_i32; 8];
    // SAFETY: The socket address, iovecs, control records and descriptor arrays
    // match the x86-64 syscall layouts and remain valid for each call.
    unsafe {
        let listener = syscall(41, 1_u64, 1_u64, 0_u64) as i32;
        let client = syscall(41, 1_u64, 1_u64, 0_u64) as i32;
        if listener < 0 || client < 0
            || syscall(49, listener, address.as_ptr(), address.len()) != 0
            || syscall(50, listener, 1_u64) != 0
            || syscall(42, client, address.as_ptr(), address.len()) != 0
            || syscall(53, 1_u64, 1_u64, 0_u64, channel.as_mut_ptr()) != 0
            || syscall(53, 1_u64, 1_u64, 0_u64, endpoint.as_mut_ptr()) != 0
            || syscall(22, pipe.as_mut_ptr()) != 0
        {
            return false;
        }

        let data = [b"r".as_ptr().addr(), 1];
        let rights = [28_i32, 0, 1, 1, listener, pipe[1], endpoint[1], 0];
        let send = [0, 0, data.as_ptr().addr(), 1, rights.as_ptr().addr(), 32, 0];
        if syscall(46, client, send.as_ptr(), 0x4040_u64) != -1
            || *__errno_location() != 109
            || syscall(46, channel[0], send.as_ptr(), 0x4040_u64) != 1
            || close(listener) != 0 || close(pipe[1]) != 0 || close(endpoint[1]) != 0
        {
            return false;
        }

        let data = [(&raw mut byte).addr(), 1];
        let mut receive = [0, 0, data.as_ptr().addr(), 1, incoming.as_mut_ptr().addr(), 32, 0];
        if syscall(47, channel[1], receive.as_mut_ptr(), 0x4000_0040_u64) != 1
            || byte != b'r' || incoming[..4] != [28, 0, 1, 1]
        {
            return false;
        }
        let [listener, writer, stream] = [incoming[4], incoming[5], incoming[6]];
        let accepted = syscall(43, listener, 0_u64, 0_u64) as i32;
        accepted >= 0
            && test_unix_socket_name(accepted.into(), address)
            && syscall(1, writer, b"p".as_ptr(), 1_usize) == 1
            && syscall(1, stream, b"s".as_ptr(), 1_usize) == 1
            && read(endpoint[0], &raw mut byte, 1) == 1 && byte == b's'
            && close(writer) == 0
            && read(pipe[0], &raw mut byte, 1) == 1
            && byte == b'p'
            && read(pipe[0], &raw mut byte, 1) == 0
            && [listener, accepted, client, pipe[0], channel[0], channel[1], stream, endpoint[0]]
                .into_iter().all(|fd| close(fd) == 0)
    }
}

fn test_socket_file(fd: i32, kind: i32) -> bool {
    let mut pair = [-1_i32; 2];
    let outgoing = [b"a".as_ptr().addr(), 1, b"b".as_ptr().addr(), 1];
    let mut incoming = [0_u8; 2];
    let mut elf = [0_u8; 4];
    let mut received = [0_i32; 6];
    // SAFETY: These arrays match x86-64 msghdr, iovec and ancillary layouts.
    unsafe {
        if fd < 0 || syscall(53, 1_u64, kind, 0_u64, pair.as_mut_ptr()) != 0 {
            return false;
        }
        let rights = [20_i32, 0, 1, 1, fd, 0];
        let message = [
            0,
            0,
            outgoing.as_ptr().addr(),
            2,
            rights.as_ptr().addr(),
            24,
            0,
        ];
        if syscall(46, pair[0], message.as_ptr(), 0x4040_u64) != 2 || close(fd) != 0 {
            return false;
        }
        let vectors = [incoming.as_mut_ptr().addr(), incoming.len()];
        let mut output = [
            0,
            0,
            vectors.as_ptr().addr(),
            1,
            received.as_mut_ptr().addr(),
            24,
            0,
        ];
        if syscall(47, pair[1], output.as_mut_ptr(), 0x4000_0040_u64) != 2
            || &incoming != b"ab"
            || output[5] != 24
            || output[6] != 0
            || received[..4] != [20, 0, 1, 1]
        {
            return false;
        }
        let fd = received[4];
        syscall(72, fd, 1_u64) == 1
            && read(fd, elf.as_mut_ptr(), elf.len()) == 4
            && &elf == b"\x7fELF"
            && close(fd) == 0
            && close(pair[0]) == 0
            && close(pair[1]) == 0
    }
}

extern "C" fn bus_handler(_: i32) {}

extern "C" fn change_bus_disposition(_: *mut u8) -> i32 {
    let ignored = [1_u64, 0, 0, 0];
    let mut old = [0_u64; 4];
    // SAFETY: Both arrays match the Linux x86-64 sigaction layout.
    unsafe {
        if syscall(13, 7_u64, ignored.as_ptr(), old.as_mut_ptr(), 8_u64) == 0
            && old[0] == bus_handler as *const () as u64
        {
            0
        } else {
            1
        }
    }
}

fn test_sigbus_disposition() -> bool {
    let action = [bus_handler as *const () as u64, 4, 0, 0];
    let mut old = [0_u64; 4];
    let mut stack = [0_u8; 8192];
    // SAFETY: Both arrays match the Linux x86-64 sigaction layout and
    // the child stack lives until the child exits.
    unsafe {
        if syscall(13, 7_u64, action.as_ptr(), old.as_mut_ptr(), 8_u64) != 0 || old != [0; 4] {
            return false;
        }
        let pid = clone(
            change_bus_disposition,
            stack.as_mut_ptr().add(stack.len()),
            0x4111,
            ptr::null_mut(),
        );
        let mut status = -1_i32;
        pid > 1
            && syscall(61, pid, &raw mut status, 0_u64, 0_u64) == i64::from(pid)
            && status == 0
            && syscall(13, 7_u64, [0_u64; 4].as_ptr(), old.as_mut_ptr(), 8_u64) == 0
            && old == action
    }
}

fn test_renameat() -> bool {
    let mut bytes = [0_u8; 4];
    // SAFETY: Path pointers are static C strings and the payload buffers are live.
    unsafe {
        if mkdir(c"/run/rename-source".as_ptr(), 0o700) != 0
            || mkdir(c"/run/rename-target".as_ptr(), 0o700) != 0
        {
            return false;
        }
        let src = open(c"/run/rename-source".as_ptr(), 0x10000);
        let dst = open(c"/run/rename-target".as_ptr(), 0x10000);
        let temp = open(c"/run/rename-source/temp".as_ptr(), 0x42, 0o600_u32);
        let target = open(c"/run/rename-target/target".as_ptr(), 0x42, 0o600_u32);
        if src < 0
            || dst < 0
            || temp < 0
            || target < 0
            || syscall(1, temp, b"save".as_ptr(), 4_usize) != 4
            || syscall(74, temp) != 0
            || syscall(264, src, c"temp".as_ptr(), dst, c"target".as_ptr()) != 0
            || open(c"/run/rename-source/temp".as_ptr(), 0) >= 0
        {
            return false;
        }
        let saved = open(c"/run/rename-target/target".as_ptr(), 0);
        saved >= 0
            && read(saved, bytes.as_mut_ptr(), bytes.len()) == 4
            && bytes == *b"save"
            && close(saved) == 0
            && close(target) == 0
            && close(temp) == 0
            && close(src) == 0
            && close(dst) == 0
    }
}

fn test_positioned_file_io() -> bool {
    let path = c"/run/pixel-test";
    let mut bytes = [9_u8; 8];
    // SAFETY: The static C path and all data buffers live through each syscall.
    unsafe {
        let fd = open(path.as_ptr(), 0x42, 0o600_u32);
        fd >= 0
            && syscall(87, path.as_ptr()) == 0
            && syscall(77, fd, 8_u64) == 0
            && syscall(18, fd, b"rgb".as_ptr(), 3_u64, 2_u64) == 3
            && syscall(17, fd, bytes.as_mut_ptr(), 3_u64, 2_u64) == 3
            && &bytes[..3] == b"rgb"
            && read(fd, bytes.as_mut_ptr(), bytes.len()) == 8
            && &bytes == b"\0\0rgb\0\0\0"
            && syscall(77, fd, 4_u64) == 0
            && syscall(17, fd, bytes.as_mut_ptr(), bytes.len(), 2_u64) == 2
            && &bytes[..2] == b"rg"
            && syscall(18, fd, b"x".as_ptr(), 1_u64, -1_i64) == -1
            && *__errno_location() == 22
            && close(fd) == 0
    }
}

fn test_process_root() -> bool {
    // SAFETY: Each path is a static C string and the descriptor is checked before use.
    unsafe {
        let root = open(c"/proc/1/root".as_ptr(), 0x10900);
        if root < 0 {
            return false;
        }
        let init = syscall(257, root, c"init".as_ptr(), 0_i32, 0_u32);
        init >= 0
            && syscall(3, init) == 0
            && close(root) == 0
            && open(c"/proc/2147483647/root".as_ptr(), 0x10000) == -1
            && *__errno_location() == 2
    }
}

fn test_credentials() -> bool {
    // SAFETY: The buffers each hold one complete u32 for the credential syscalls.
    unsafe {
        let mut real = u32::MAX;
        let mut effective = u32::MAX;
        let mut saved = u32::MAX;
        [102, 104, 107, 108, 115].into_iter().all(|number| syscall(number, 0_u64) == 0)
            && syscall(118, &raw mut real, &raw mut effective, &raw mut saved) == 0
            && [real, effective, saved] == [0; 3]
            && syscall(120, &raw mut real, &raw mut effective, 0_u64) == -1
            && *__errno_location() == 14
            && syscall(115, -1_i32, 0_u64) == -1
            && *__errno_location() == 22
    }
}

static ALARM_DELIVERED: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);

extern "C" fn record_alarm(signal: i32) {
    ALARM_DELIVERED.store(signal, core::sync::atomic::Ordering::Relaxed);
}

fn test_alarm_handler() -> bool {
    unsafe extern "C" {
        fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
    }
    // SAFETY: The signal target is a C ABI handler and poll requests zero descriptors.
    unsafe {
        signal(14, record_alarm) != usize::MAX
            && syscall(37, 1_u32) == 0
            && syscall(7, 0_u64, 0_u64, 3000_i32) == -1
            && *__errno_location() == 4
            && ALARM_DELIVERED.load(core::sync::atomic::Ordering::Relaxed) == 14
            && syscall(37, 0_u32) == 0
    }
}

static ALT_HANDLER_RESULT: AtomicI32 = AtomicI32::new(0);
static ALT_HANDLER_STACK: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

extern "C" fn record_alternate_alarm(_: i32) {
    let mut old = [0_u64; 3];
    let disabled = [0_u64, 2, 0];
    // SAFETY: The stack records are live. Linux must reject disabling an active stack.
    let ok = unsafe {
        syscall(131, 0_u64, old.as_mut_ptr()) == 0
            && old[1] == 1
            && syscall(131, disabled.as_ptr(), 0_u64) == -1
            && *__errno_location() == 1
    };
    ALT_HANDLER_STACK.store(old.as_ptr().addr(), Ordering::Relaxed);
    ALT_HANDLER_RESULT.store(i32::from(ok), Ordering::Relaxed);
}

fn test_alternate_signal_stack() -> bool {
    const SIZE: usize = 16 * 1024;
    let mut action = [0_u64; 4];
    let mut old = [0_u64; 3];
    let disabled = [0_u64, 2, 0];
    // SAFETY: mmap supplies writable stack storage. The new and previous
    // stack and signal action records use the x86-64 Linux layouts.
    unsafe {
        let base = mmap(ptr::null_mut(), SIZE, 3, 0x22, -1, 0).addr();
        if base == usize::MAX {
            return false;
        }
        let new = [base as u64, 0, SIZE as u64];
        let valid = syscall(131, 0_u64, old.as_mut_ptr()) == 0
            && old == disabled
            && syscall(131, new.as_ptr(), old.as_mut_ptr()) == 0
            && old == disabled
            && syscall(13, 14_i32, 0_u64, action.as_mut_ptr(), 8_u64) == 0;
        action[0] = record_alternate_alarm as *const () as u64;
        action[1] |= 0x0800_0000;
        valid
            && syscall(13, 14_i32, action.as_ptr(), 0_u64, 8_u64) == 0
            && syscall(37, 1_u32) == 0
            && syscall(7, 0_u64, 0_u64, 3000_i32) == -1
            && *__errno_location() == 4
            && ALT_HANDLER_RESULT.load(Ordering::Relaxed) == 1
            && (base..base + SIZE).contains(&ALT_HANDLER_STACK.load(Ordering::Relaxed))
            && syscall(131, disabled.as_ptr(), old.as_mut_ptr()) == 0
            && old == new
            && syscall(131, 0_u64, old.as_mut_ptr()) == 0
            && old == disabled
            && syscall(11, base, SIZE) == 0
    }
}

static CHILD_NOTIFICATION: AtomicI32 = AtomicI32::new(-1);

extern "C" fn notify_child(signal: i32) {
    record_alarm(signal);
    let fd = CHILD_NOTIFICATION.load(Ordering::Acquire);
    if fd >= 0 {
        // SAFETY: The receiving parent keeps the pipe open through handler return.
        unsafe { write(fd, b"x".as_ptr(), 1) };
    }
}

extern "C" fn install_child_handler(_: *mut u8) -> *mut u8 {
    unsafe extern "C" {
        fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
    }
    // SAFETY: The signal target has the C ABI and static lifetime.
    let failed = unsafe { signal(17, notify_child) == usize::MAX };
    ptr::without_provenance_mut(usize::from(failed))
}

fn test_child_handler() -> bool {
    let mut thread = 0;
    let mut outcome = ptr::null_mut();
    // SAFETY: The thread writes its result through join and wait4 gets a writable status.
    unsafe {
        if pthread_create(&raw mut thread, ptr::null(), install_child_handler, ptr::null_mut()) != 0
            || pthread_join(thread, &raw mut outcome) != 0
            || !outcome.is_null()
        {
            return false;
        }
        let mut pipe = [-1_i32; 2];
        if syscall(22, pipe.as_mut_ptr()) != 0 {
            return false;
        }
        CHILD_NOTIFICATION.store(pipe[1], Ordering::Release);
        let child = syscall(57);
        if child == 0 {
            syscall(231, 23_i32);
            return false;
        }
        // If preempted before poll, the handler has already made the pipe
        // readable. Otherwise the signal must interrupt poll with EINTR.
        let mut pollfd = [pipe[0], 1_i32];
        let result = syscall(7, pollfd.as_mut_ptr(), 1_u64, 1000_i32);
        let notified = (result == 1 && pollfd[1] >> 16 == 1)
            || (result == -1 && *__errno_location() == 4);
        CHILD_NOTIFICATION.store(-1, Ordering::Release);
        let mut status = -1_i32;
        let mut byte = 0;
        child > 0 && notified
            && ALARM_DELIVERED.load(Ordering::Acquire) == 17
            && close(pipe[1]) == 0
            && read(pipe[0], &raw mut byte, 1) == 1 && byte == b'x'
            && close(pipe[0]) == 0
            && syscall(61, child, &raw mut status, 0_i32, 0_u64) == child
            && status == 23 << 8
    }
}

fn test_abort_signal() -> bool {
    unsafe extern "C" {
        fn abort() -> !;
        fn fork() -> i32;
    }
    // SAFETY: Only the forked fixture aborts. wait4 receives writable status storage.
    unsafe {
        let child = i64::from(fork());
        if child == 0 {
            abort();
        }
        let mut status = -1_i32;
        child > 0 && syscall(61, child, &raw mut status, 0_i32, 0_u64) == child && status == 6
    }
}

fn test_control_handler() -> bool {
    unsafe extern "C" {
        fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
    }
    // SAFETY: The handler has the C ABI and wait4 receives a valid status pointer.
    unsafe {
        let worker = syscall(57);
        if worker == 0 {
            let passed = signal(15, record_alarm) != usize::MAX
                && syscall(62, getpid(), 15_i32) == 0
                && ALARM_DELIVERED.load(core::sync::atomic::Ordering::Relaxed) == 15;
            syscall(231, i32::from(!passed));
            return false;
        }
        let mut status = -1_i32;
        worker > 0 && syscall(61, worker, &raw mut status, 0_i32, 0_u64) == worker && status == 0
    }
}

fn test_parent_death() -> bool {
    // SAFETY: The wait and prctl output pointers each point to a writable i32.
    unsafe {
        let parent = syscall(57);
        if parent == 0 {
            // A timer tick may switch tasks at any instruction. Do not let
            // the parent exit until its child has armed PDEATHSIG.
            let mut ready = [-1_i32; 2];
            if syscall(22, ready.as_mut_ptr()) != 0 {
                syscall(231, 1_i32);
            }
            let child = syscall(57);
            if child == 0 {
                close(ready[0]);
                let mut signal = 0_i32;
                if syscall(157, 1_i32, 15_i32) != 0
                    || syscall(157, 2_i32, &raw mut signal) != 0
                    || signal != 15
                    || write(ready[1], b"x".as_ptr(), 1) != 1
                {
                    syscall(231, 1_i32);
                }
                syscall(7, 0_u64, 0_u64, 2000_i32);
                syscall(231, 2_i32);
            }
            close(ready[1]);
            let mut byte = 0;
            let armed = child > 0 && read(ready[0], &raw mut byte, 1) == 1 && byte == b'x';
            syscall(231, i32::from(!armed));
        }
        let mut status = -1_i32;
        parent > 0
            && syscall(61, parent, &raw mut status, 0_i32, 0_u64) == parent
            && status == 0
            && syscall(61, -1_i32, &raw mut status, 0_i32, 0_u64) > 0
            && status == 15
    }
}

fn test_own_process_root() -> bool {
    // SAFETY: The pathname is static and the descriptor is checked before closing.
    unsafe {
        let root = open(c"/proc/self/root".as_ptr(), 0x10000);
        root >= 0 && close(root) == 0
    }
}

fn test_account_switch() -> bool {
    // SAFETY: All paths are NUL-terminated and wait4 and group buffers remain live.
    unsafe {
        if syscall(151, 3_u32) != 0
            || syscall(151, 4_u32) != -1
            || *__errno_location() != 22
            || syscall(152) != 0
            || mkdir(c"/run/login-test".as_ptr(), 0o777) != 0
        {
            return false;
        }
        let private = open(c"/run/login-test/private".as_ptr(), 0x41, 0o600);
        if private < 0 || close(private) != 0
            || syscall(90, c"/run/login-test".as_ptr(), 0o1777_u32) != 0
        {
            return false;
        }
        let granted = open(c"/run/login-test/granted".as_ptr(), 0x41, 0o600);
        if granted < 0 || close(granted) != 0
            || syscall(92, c"/run/login-test/granted".as_ptr(), 1001_u32, 1001_u32) != 0
        {
            return false;
        }
        let pid = syscall(57);
        if pid == 0 {
            let group = 1234_u32;
            let passed = syscall(116, 1_i32, &raw const group) == 0
                && syscall(119, 1001_u32, 1001_u32, 1001_u32) == 0
                && syscall(117, 1001_u32, 1001_u32, 1001_u32) == 0
                && syscall(102) == 1001
                && syscall(108) == 1001
                && open(c"/proc/1/root".as_ptr(), 0x10000) == -1
                && *__errno_location() == 13
                && test_own_process_root()
                && mkdir(c"/run/".as_ptr(), 0o755) == -1
                && *__errno_location() == 17
                && mkdir(c"/cosmic-denied-test".as_ptr(), 0o700) == -1
                && *__errno_location() == 13
                && syscall(115, 0_i32) == 1
                && syscall(105, 0_u32) == -1
                && *__errno_location() == 1
                && open(c"/run/login-test/private".as_ptr(), 0) == -1
                && *__errno_location() == 13
                && syscall(87, c"/run/login-test/private".as_ptr()) == -1
                && *__errno_location() == 1
                && syscall(92, c"/run/login-test/granted".as_ptr(), 0_u32, 0_u32) == -1
                && *__errno_location() == 1
                && syscall(87, c"/run/login-test/granted".as_ptr()) == 0
                && create_as_user();
            syscall(231, i32::from(!passed));
            return false;
        }
        let mut status = -1_i32;
        pid > 0
            && syscall(61, pid, &raw mut status, 0_i32, 0_u64) == pid
            && status == 0
            && syscall(102) == 0
    }
}

fn create_as_user() -> bool {
    // SAFETY: The fixture provides valid NUL-terminated paths.
    unsafe {
        let fd = open(c"/run/login-test/user-file".as_ptr(), 0x41, 0o600);
        fd >= 0
            && close(fd) == 0
            && syscall(90, c"/run/login-test/user-file".as_ptr(), 0o640_u32) == 0
            && syscall(87, c"/run/login-test/user-file".as_ptr()) == 0
    }
}

fn test_keyboard_device() -> bool {
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    let mut event = [0_u8; 24];
    let marker = b"HATOS PS/2 fixture waiting\n";
    // SAFETY: Paths are static C strings and the buffer holds a complete event.
    unsafe {
        let keyboard = open(c"/dev/input/event0".as_ptr(), 0x802);
        let sysfs = open(c"/sys/dev/char/13:64/dev".as_ptr(), 0);
        let mut identity = [0_u16; 4];
        let mut key_bits = [0_u8; 16];
        let clock = 1_i32;
        if keyboard < 0
            || sysfs < 0
            || read(sysfs, event.as_mut_ptr(), 6) != 6
            || &event[..6] != b"13:64\n"
            || close(sysfs) != 0
            || syscall(16, keyboard, 0x8008_4502_u64, identity.as_mut_ptr()) != 0
            || identity != [0x11, 1, 1, 1]
            || syscall(16, keyboard, 0x8010_4521_u64, key_bits.as_mut_ptr()) != 16
            || key_bits[3] & (1 << 6) == 0
            || ioctl(keyboard, 0x4004_45a0, &raw const clock) != 0
            || read(keyboard, event.as_mut_ptr(), event.len()) != -1
            || *__errno_location() != 11
            || write(1, marker.as_ptr(), marker.len()) != marker.len() as isize
        {
            return false;
        }
        let mut poll = PollFd {
            fd: keyboard,
            events: 1,
            revents: 0,
        };
        syscall(7, &raw mut poll, 1_u64, if cfg!(hatos_hardware_input) { 120_000_i32 } else { 5000_i32 }) == 1
            && poll.revents == 1
            && read(keyboard, event.as_mut_ptr(), event.len()) == 24
            && event[16..24] == [1, 0, 30, 0, 1, 0, 0, 0]
            && close(keyboard) == 0
    }
}

fn test_pointer_device() -> bool {
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    let mut event = [0_u8; 24];
    let marker = b"HATOS PS/2 pointer fixture waiting\n";
    // SAFETY: The device path is NUL-terminated and all syscall buffers remain live.
    unsafe {
        let pointer = open(c"/dev/input/event1".as_ptr(), 0x800);
        if pointer < 0 || write(1, marker.as_ptr(), marker.len()) != marker.len() as isize {
            return false;
        }
        let mut poll = PollFd {
            fd: pointer,
            events: 1,
            revents: 0,
        };
        syscall(7, &raw mut poll, 1_u64, if cfg!(hatos_hardware_input) { 120_000_i32 } else { 5000_i32 }) == 1
            && poll.revents == 1
            && read(pointer, event.as_mut_ptr(), event.len()) == 24
            && event[16..24] == [2, 0, 0, 0, 19, 0, 0, 0]
            && close(pointer) == 0
    }
}
