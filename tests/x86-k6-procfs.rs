//! Static musl /init for the x86-64 UEFI smoke of contract K6
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md, with K12 for the per-thread stat file).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k6`. It reads
//! every file K6 names and checks its Linux format:
//!
//! - `/proc/self/fd` is a directory with one entry per open descriptor. It lists 0, 1, 2 and
//!   a new memfd, and it does not list a descriptor that was closed.
//! - `/proc/self/task` lists this thread, and `/proc/self/task/<tid>/stat` exists.
//! - `/proc/self/stat` has 52 fields in Linux order, names this process and its parent, and
//!   its fields that HATOS cannot supply are zero (K6, K12).
//! - `/proc/self/status` has the `Name`, `Pid`, `PPid`, `Tgid`, `Uid`, `Gid`, `Threads` and
//!   `VmSize` lines in Linux form.
//! - `/proc/self/maps` parses line by line. It has the stack as `rw-p` and a shared memfd
//!   mapping as `rw-s`, at the addresses this process holds.
//! - `/proc/cpuinfo` starts with a `processor` line, and `/proc/meminfo` has its keys in kB.
//! - `/proc/self/ns/user` and `/proc/self/ns/mnt` read as links such as `user:[4026531837]`.
//!
//! Fields HATOS cannot supply are zero, not absent, so the fixture checks the presence and count
//! of fields. It does not check their values. The fixture passes on the x86-64 kernel once
//! every file is generated. Linux passes it too, as the control run.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_long, c_void},
    hint::black_box,
    panic::PanicInfo,
    str,
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, data: *const c_void, count: usize) -> isize;
    fn mount(
        source: *const c_char,
        target: *const c_char,
        kind: *const c_char,
        flags: usize,
        data: *const c_void,
    ) -> c_int;
    fn dup2(source: c_int, target: c_int) -> c_int;
    fn getpid() -> c_int;
    fn getppid() -> c_int;
    fn ftruncate(fd: c_int, length: i64) -> c_int;
    fn mmap(
        address: *mut c_void,
        length: usize,
        protection: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    fn _exit(status: c_int) -> !;
}

const SYS_GETDENTS64: c_long = 217;
const SYS_GETTID: c_long = 186;
const SYS_READLINK: c_long = 89;
const SYS_MEMFD_CREATE: c_long = 319;
const O_RDONLY: c_int = 0;
const O_DIRECTORY: c_int = 0o200000;
const O_CLOEXEC: c_int = 0o2000000;
const PROT_READ_WRITE: c_int = 3;
const MAP_SHARED: c_int = 1;
const MAP_FAILED: usize = usize::MAX;
const PAGE: usize = 4096;
/// Fields of `/proc/<pid>/stat` as `proc(5)` numbers them.
const STAT_FIELDS: usize = 52;
/// Index, after the command name, of `num_threads` (field 20): the 17th field after `)`.
const STAT_NUM_THREADS_INDEX: usize = 17;
/// A descriptor number that `dup2` takes and `close` releases before the listing.
const CLOSED_DESCRIPTOR: c_int = 100;
const STATE_CHARS: &str = "RSDZTtWXxKPI";
const MEMINFO_KEYS: [&str; 7] = [
    "MemTotal:",
    "MemFree:",
    "MemAvailable:",
    "Buffers:",
    "Cached:",
    "SwapTotal:",
    "SwapFree:",
];

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr().cast(), message.len()) };
}

/// Prints `label` when a check fails, and returns the check's result.
fn check(label: &[u8], passed: bool) -> bool {
    if !passed {
        say(b"HATOS K6 failed: ");
        say(label);
        say(b"\n");
    }
    passed
}

/// Mounts procfs on the empty `/proc` directory of the initramfs. The kernel does not mount it
/// before `/init` runs, as the base fixture does not either.
fn mount_proc() -> bool {
    // SAFETY: All three names are NUL-terminated static C strings, and no data is passed.
    let mounted = unsafe {
        mount(
            c"proc".as_ptr(),
            c"/proc".as_ptr(),
            c"proc".as_ptr(),
            0,
            core::ptr::null(),
        )
    };
    mounted == 0
}

/// Formats `value` in decimal at the end of `buffer`, and returns the digits.
fn decimal(mut value: u64, buffer: &mut [u8; 20]) -> &str {
    let mut start = buffer.len();
    loop {
        start -= 1;
        buffer[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    str::from_utf8(&buffer[start..]).unwrap_or("")
}

/// Joins `parts` and a trailing NUL into `buffer`, and returns the NUL-terminated path.
fn nul_path<'a>(parts: &[&str], buffer: &'a mut [u8; 64]) -> &'a [u8] {
    let mut length = 0;
    for part in parts {
        buffer[length..length + part.len()].copy_from_slice(part.as_bytes());
        length += part.len();
    }
    buffer[length] = 0;
    &buffer[..=length]
}

/// Reads the file named by the NUL-terminated `path` into `buffer`, and returns its length.
fn read_file(path: &[u8], buffer: &mut [u8]) -> Option<usize> {
    // SAFETY: path ends with a NUL and lives for the call. open reads only the path.
    let fd = unsafe { open(path.as_ptr().cast(), O_RDONLY | O_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    let mut length = 0;
    let result = loop {
        if length == buffer.len() {
            break Some(length);
        }
        // SAFETY: The unread tail of buffer is writable for the count passed, and fd is open.
        let count = unsafe {
            read(
                fd,
                buffer[length..].as_mut_ptr().cast(),
                buffer.len() - length,
            )
        };
        if count < 0 {
            break None;
        }
        if count == 0 {
            break Some(length);
        }
        length += count as usize;
    };
    // SAFETY: fd is the descriptor opened above, and it is not used after this call.
    unsafe { close(fd) };
    result
}

/// Reads a whole text file into `buffer` as UTF-8.
fn read_text<'a>(path: &[u8], buffer: &'a mut [u8]) -> Option<&'a str> {
    let length = read_file(path, buffer)?;
    str::from_utf8(&buffer[..length]).ok()
}

/// The names in the directory at `path`, one by one, through `getdents64`. Returns `None` when
/// the path cannot be opened as a directory.
fn directory_names(path: &[u8], mut visit: impl FnMut(&[u8])) -> Option<()> {
    // SAFETY: path ends with a NUL and lives for the call. O_DIRECTORY refuses a file.
    let fd = unsafe { open(path.as_ptr().cast(), O_RDONLY | O_DIRECTORY | O_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    let mut buffer = [0_u8; 1024];
    let result = loop {
        // SAFETY: buffer is writable for its length, and fd is the directory opened above.
        let count = unsafe {
            syscall(
                SYS_GETDENTS64,
                c_long::from(fd),
                buffer.as_mut_ptr(),
                buffer.len(),
            )
        };
        if count < 0 {
            break None;
        }
        if count == 0 {
            break Some(());
        }
        let end = count as usize;
        let mut offset = 0;
        while offset < end {
            let record = u16::from_ne_bytes([buffer[offset + 16], buffer[offset + 17]]) as usize;
            let name_start = offset + 19;
            let name_end = offset + record;
            let name = &buffer[name_start..name_end];
            let name = name.split(|byte| *byte == 0).next().unwrap_or(&[]);
            visit(name);
            offset += record;
        }
    };
    // SAFETY: fd is the descriptor opened above, and it is not used after this call.
    unsafe { close(fd) };
    result
}

/// Whether the directory at `path` lists `wanted`.
fn lists(path: &[u8], wanted: &str) -> bool {
    let mut found = false;
    let listed = directory_names(path, |name| found |= name == wanted.as_bytes());
    listed.is_some() && found
}

/// The first field after the command name in `/proc/<pid>/stat`, and the other fields.
fn stat_fields(text: &str) -> Option<(&str, &str, &str)> {
    let open_paren = text.find('(')?;
    let close_paren = text.rfind(')')?;
    let head = text[..open_paren].trim_end();
    let command = &text[open_paren + 1..close_paren];
    let tail = text[close_paren + 1..].trim_start();
    Some((head, command, tail))
}

/// Checks `/proc/<pid>/stat` for this process or thread: 52 fields in Linux order.
fn check_stat(path: &[u8], id: i32, parent: i32) -> bool {
    let mut buffer = [0_u8; 2048];
    let Some(text) = read_text(path, &mut buffer) else {
        return check(b"read a stat file", false);
    };
    let Some((head, command, tail)) = stat_fields(text) else {
        return check(b"stat file has a parenthesised command", false);
    };
    let fields: [&str; STAT_FIELDS - 2] = {
        let mut out = [""; STAT_FIELDS - 2];
        let mut count = 0;
        for field in tail.split_ascii_whitespace() {
            if count == out.len() {
                break;
            }
            out[count] = field;
            count += 1;
        }
        out
    };
    let total = tail.split_ascii_whitespace().count();
    let state_ok = fields[0].len() == 1 && STATE_CHARS.contains(fields[0]);
    let threads = fields[STAT_NUM_THREADS_INDEX].parse::<u32>().ok();
    check(b"stat file has 52 fields", total == STAT_FIELDS - 2)
        & check(
            b"stat file names the process id",
            head.parse::<i32>().ok() == Some(id),
        )
        & check(b"stat file names the command init", command == "init")
        & check(b"stat file state is a Linux state letter", state_ok)
        & check(
            b"stat file names the parent",
            fields[1].parse::<i32>().ok() == Some(parent),
        )
        & check(
            b"stat file has a thread count",
            threads.is_some_and(|count| count >= 1),
        )
}

/// Parses one line of `/proc/self/maps`: `start-end perms offset dev inode [path]`.
fn map_line(line: &str) -> Option<(usize, usize, &str)> {
    let mut parts = line.split_ascii_whitespace();
    let (start, end) = parts.next()?.split_once('-')?;
    let start = usize::from_str_radix(start, 16).ok()?;
    let end = usize::from_str_radix(end, 16).ok()?;
    let perms = parts.next()?;
    usize::from_str_radix(parts.next()?, 16).ok()?;
    let device = parts.next()?;
    device.split_once(':')?;
    parts.next()?.parse::<u64>().ok()?;
    if perms.len() != 4 || start >= end {
        return None;
    }
    Some((start, end, perms))
}

/// Checks `/proc/self/maps`: every line parses, and the two addresses are mapped with the
/// protections they were given.
fn check_maps(stack: usize, shared: usize) -> bool {
    let mut buffer = [0_u8; 16384];
    let Some(text) = read_text(b"/proc/self/maps\0", &mut buffer) else {
        return check(b"read /proc/self/maps", false);
    };
    let mut parsed = true;
    let mut stack_mapped = false;
    let mut shared_mapped = false;
    for line in text.lines().filter(|line| !line.is_empty()) {
        let Some((start, end, perms)) = map_line(line) else {
            parsed = false;
            break;
        };
        stack_mapped |= (start..end).contains(&stack) && perms == "rw-p";
        shared_mapped |= (start..end).contains(&shared) && perms == "rw-s";
    }
    check(b"every maps line has Linux fields", parsed)
        & check(b"the stack is a private rw mapping in maps", stack_mapped)
        & check(
            b"the shared memfd is a shared rw mapping in maps",
            shared_mapped,
        )
}

/// The value after `key` on the first line that starts with it, without its spacing.
fn field_of<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .find_map(|line| line.strip_prefix(key))
        .map(str::trim)
}

/// Checks `/proc/self/status` for the names and counts that K6 requires.
fn check_status(pid: i32, parent: i32) -> bool {
    let mut buffer = [0_u8; 4096];
    let Some(text) = read_text(b"/proc/self/status\0", &mut buffer) else {
        return check(b"read /proc/self/status", false);
    };
    let uids = field_of(text, "Uid:").map(|value| value.split_ascii_whitespace().count());
    let gids = field_of(text, "Gid:").map(|value| value.split_ascii_whitespace().count());
    let vm_size = field_of(text, "VmSize:").is_some_and(|value| value.ends_with("kB"));
    check(
        b"status has Name: init",
        field_of(text, "Name:") == Some("init"),
    ) & check(
        b"status has Pid: of this process",
        field_of(text, "Pid:").and_then(|v| v.parse::<i32>().ok()) == Some(pid),
    ) & check(
        b"status has Tgid: of this process",
        field_of(text, "Tgid:").and_then(|v| v.parse::<i32>().ok()) == Some(pid),
    ) & check(
        b"status has PPid: of the parent",
        field_of(text, "PPid:").and_then(|v| v.parse::<i32>().ok()) == Some(parent),
    ) & check(b"status has four Uid: values", uids == Some(4))
        & check(b"status has four Gid: values", gids == Some(4))
        & check(
            b"status has a Threads: count",
            field_of(text, "Threads:")
                .and_then(|v| v.parse::<u32>().ok())
                .is_some_and(|count| count >= 1),
        )
        & check(b"status has VmSize: in kB", vm_size)
}

/// Checks `/proc/cpuinfo` and `/proc/meminfo` in Linux format.
fn check_hardware_files() -> bool {
    let mut cpu = [0_u8; 4096];
    let cpu_ok = read_text(b"/proc/cpuinfo\0", &mut cpu)
        .is_some_and(|text| text.starts_with("processor\t:"));
    let mut mem = [0_u8; 4096];
    let Some(text) = read_text(b"/proc/meminfo\0", &mut mem) else {
        return check(b"read /proc/meminfo", false);
    };
    let keys_ok = MEMINFO_KEYS.iter().all(|key| {
        field_of(text, key)
            .and_then(|value| value.strip_suffix("kB"))
            .is_some_and(|number| number.trim().parse::<u64>().is_ok())
    });
    check(b"cpuinfo starts with a processor line", cpu_ok)
        & check(b"meminfo has its keys in kB", keys_ok)
}

/// Checks `/proc/self/fd`: one entry per open descriptor, and none for a closed one.
fn check_fd_directory(memfd: c_int) -> bool {
    let mut memfd_digits = [0_u8; 20];
    let mut zero_digits = [0_u8; 20];
    let mut one_digits = [0_u8; 20];
    let mut two_digits = [0_u8; 20];
    let mut closed_digits = [0_u8; 20];
    let memfd_name = decimal(memfd as u64, &mut memfd_digits);
    let zero = decimal(0, &mut zero_digits);
    let one = decimal(1, &mut one_digits);
    let two = decimal(2, &mut two_digits);
    let closed = decimal(CLOSED_DESCRIPTOR as u64, &mut closed_digits);
    let path = b"/proc/self/fd\0";
    check(
        b"/proc/self/fd is a directory",
        directory_names(path, |_| {}).is_some(),
    ) & check(b"/proc/self/fd lists descriptor 0", lists(path, zero))
        & check(b"/proc/self/fd lists descriptor 1", lists(path, one))
        & check(b"/proc/self/fd lists descriptor 2", lists(path, two))
        & check(
            b"/proc/self/fd lists the open memfd",
            lists(path, memfd_name),
        )
        & check(
            b"/proc/self/fd omits a closed descriptor",
            !lists(path, closed),
        )
}

/// Checks `/proc/self/task`, and `/proc/self/task/<tid>/stat` for this thread.
fn check_task_files(pid: i32, tid: i32, parent: i32) -> bool {
    let mut number = [0_u8; 20];
    let name = decimal(tid as u64, &mut number);
    let listed = lists(b"/proc/self/task\0", name);
    let mut path_buffer = [0_u8; 64];
    let path = nul_path(&["/proc/self/task/", name, "/stat"], &mut path_buffer);
    check(b"/proc/self/task lists this thread", listed)
        & check(
            b"thread tid is the process id of the main thread",
            tid == pid,
        )
        & check_stat(path, tid, parent)
}

/// `/proc/self/ns/user` and `/proc/self/ns/mnt` name the namespaces in Linux form (K6).
fn check_namespaces() -> bool {
    check(
        b"/proc/self/ns/user names the user namespace",
        names_namespace(b"/proc/self/ns/user\0", b"user:["),
    ) & check(
        b"/proc/self/ns/mnt names the mount namespace",
        names_namespace(b"/proc/self/ns/mnt\0", b"mnt:["),
    )
}

/// Whether the link at `path` reads as `prefix`, a decimal number and `]`.
fn names_namespace(path: &[u8], prefix: &[u8]) -> bool {
    let mut link = [0_u8; 64];
    // SAFETY: The path ends with a NUL. readlink writes at most the length of the buffer.
    let length = unsafe { syscall(SYS_READLINK, path.as_ptr(), link.as_mut_ptr(), link.len()) };
    let Some(text) = usize::try_from(length).ok().and_then(|end| link.get(..end)) else {
        return false;
    };
    text.strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(b"]"))
        .is_some_and(|number| !number.is_empty() && number.iter().all(u8::is_ascii_digit))
}

/// Maps one page of a memfd shared and returns its address, for the maps check.
fn shared_page() -> Option<(c_int, usize)> {
    // SAFETY: The name is a NUL-terminated string, and the flags are the ones K6 needs.
    let fd = unsafe { syscall(SYS_MEMFD_CREATE, c"hatos-k6".as_ptr(), 1 as c_long) } as c_int;
    if fd < 0 {
        return None;
    }
    // SAFETY: fd is the descriptor created above, and ftruncate reads no memory.
    if unsafe { ftruncate(fd, PAGE as i64) } != 0 {
        return None;
    }
    // SAFETY: mmap reads no caller memory. A null hint lets the kernel choose the address.
    let address = unsafe {
        mmap(
            core::ptr::null_mut(),
            PAGE,
            PROT_READ_WRITE,
            MAP_SHARED,
            fd,
            0,
        )
    } as usize;
    (address != MAP_FAILED).then_some((fd, address))
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    // SAFETY: getpid and getppid take no arguments and read no memory.
    let pid = unsafe { getpid() };
    // SAFETY: As for getpid.
    let parent = unsafe { getppid() };
    // SAFETY: gettid takes no arguments and reads no memory.
    let tid = unsafe { syscall(SYS_GETTID) } as i32;
    let Some((memfd, shared)) = shared_page() else {
        say(b"HATOS K6 procfs: FAIL memfd\n");
        // SAFETY: Ends the fixture.
        unsafe { _exit(1) }
    };
    let stack_marker = 0_u8;
    let stack = black_box(&stack_marker) as *const u8 as usize;
    // SAFETY: dup2 copies descriptor 0 to a free descriptor number and touches no memory.
    unsafe { dup2(0, CLOSED_DESCRIPTOR) };
    // SAFETY: Closes the descriptor that dup2 created, so the listing must omit it.
    unsafe { close(CLOSED_DESCRIPTOR) };
    let passed = check(b"mount procfs at /proc", mount_proc())
        && check_fd_directory(memfd)
        && check_task_files(pid, tid, parent)
        && check_stat(b"/proc/self/stat\0", pid, parent)
        && check_status(pid, parent)
        && check_maps(stack, shared)
        && check_hardware_files()
        && check_namespaces();
    if passed {
        say(b"HATOS K6 procfs: PASS\n");
        // SAFETY: Ends the fixture.
        unsafe { _exit(0) }
    }
    say(b"HATOS K6 procfs: FAIL\n");
    // SAFETY: Ends the fixture.
    unsafe { _exit(1) }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K6 procfs: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
