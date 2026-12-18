//! Static musl /init for the x86-64 UEFI smoke of contract K27
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md, with K6 for the caller's own files).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k27`. The fixture
//! mounts procfs on the empty `/proc` directory, then:
//!
//! 1. Forks child A, which execs `/exec-child` with the arguments `-contentproc -childID 7`. A
//!    polls `/proc/<A>/cmdline` until it holds those arguments, so exec has run.
//! 2. Checks `/proc/<A>/cmdline` byte for byte: the argv, each argument ended by a NUL.
//! 3. Checks `/proc/<A>/stat` (52 fields, name `exec-child`, parent this process) and
//!    `/proc/<A>/status` (`Name`, `Pid`, `PPid`, `Uid` and `Gid`).
//! 4. Checks that the listing of `/proc` names A and this process.
//! 5. Checks that this process's `/proc/<pid>/cmdline` is `/init`, its boot argv.
//! 6. Forks child B, which drops to uid 1000 and reads `/proc/<A>/cmdline` and `stat`. Any
//!    process may read another's files, as Linux allows, so B must succeed.
//! 7. Kills A with SIGKILL and reaps it. Then `/proc/<A>/stat` and `/proc/<A>/status` fail with
//!    ENOENT, and the listing of `/proc` no longer names A. A dead process is not listed.
//! 8. Checks that `/proc/999999/stat` fails with ENOENT. No such process exists.
//!
//! The script expects one failure record for A's SIGKILL (K26), and no other record.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_long, c_void},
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
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn nanosleep(request: *const Timespec, remaining: *mut Timespec) -> c_int;
    fn getpid() -> c_int;
    fn __errno_location() -> *mut c_int;
    fn _exit(status: c_int) -> !;
}

/// The C `struct timespec` on x86-64.
#[repr(C)]
struct Timespec {
    seconds: c_long,
    nanoseconds: c_long,
}

const SYS_FORK: c_long = 57;
const SYS_KILL: c_long = 62;
const SYS_EXECVE: c_long = 59;
const SYS_GETDENTS64: c_long = 217;
const SYS_SETUID: c_long = 105;
const ZERO: c_long = 0;
const SIGKILL: c_int = 9;
const O_RDONLY: c_int = 0;
const O_DIRECTORY: c_int = 0o200000;
const O_CLOEXEC: c_int = 0o2000000;
const ENOENT: c_int = 2;
/// Fields of `/proc/<pid>/stat` as `proc(5)` numbers them.
const STAT_FIELDS: usize = 52;
/// The argument that marks a process as child A, which exec starts with `/exec-child`.
const CHILD_ARGUMENT: &[u8] = b"-contentproc";
/// The exact `cmdline` of child A: each argument followed by a NUL.
const CHILD_CMDLINE: &[u8] = b"/exec-child\0-contentproc\0-childID\07\0";
/// Polls of `/proc/<A>/cmdline` before the fixture gives up on exec, 10 ms apart.
const POLLS: usize = 500;
const POLL_NANOSECONDS: c_long = 10_000_000;
/// How long child A sleeps before it exits on its own. The fixture kills it long before that.
const SLEEP_SECONDS: c_long = 30;
const USER_UID: c_long = 1000;

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr().cast(), message.len()) };
}

/// Prints `label` when a check fails, and returns the check's result.
fn check(label: &[u8], passed: bool) -> bool {
    if !passed {
        say(b"HATOS K27 failed: ");
        say(label);
        say(b"\n");
    }
    passed
}

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

/// Sleeps for `nanoseconds`.
fn pause(seconds: c_long, nanoseconds: c_long) {
    let request = Timespec {
        seconds,
        nanoseconds,
    };
    // SAFETY: The request is a readable Timespec for the call, and no remainder is wanted.
    unsafe { nanosleep(&raw const request, core::ptr::null_mut()) };
}

/// Mounts procfs on the empty `/proc` directory of the initramfs.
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

/// Reads the file named by the NUL-terminated `path` into `buffer`, and returns its length. An
/// error, such as ENOENT, returns `None`.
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

/// Whether opening the NUL-terminated `path` fails with ENOENT.
fn missing(path: &[u8]) -> bool {
    // SAFETY: path ends with a NUL and lives for the call. open reads only the path.
    let fd = unsafe { open(path.as_ptr().cast(), O_RDONLY | O_CLOEXEC) };
    if fd >= 0 {
        // SAFETY: fd is the descriptor opened above, and it is not used after this call.
        unsafe { close(fd) };
        return false;
    }
    errno() == ENOENT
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

/// The value after `key` on the first line that starts with it, without its spacing.
fn field_of<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .find_map(|line| line.strip_prefix(key))
        .map(str::trim)
}

/// Checks `/proc/<pid>/stat` for a process named `name` whose parent is `parent`: 52 fields.
fn check_stat(pid: c_int, name: &str, parent: c_int) -> bool {
    let mut number = [0_u8; 20];
    let digits = decimal(pid as u64, &mut number);
    let mut path_buffer = [0_u8; 64];
    let path = nul_path(&["/proc/", digits, "/stat"], &mut path_buffer);
    let mut buffer = [0_u8; 2048];
    let Some(text) = read_text(path, &mut buffer) else {
        return check(b"read /proc/<pid>/stat", false);
    };
    let open_paren = text.find('(');
    let close_paren = text.rfind(')');
    let (Some(open_paren), Some(close_paren)) = (open_paren, close_paren) else {
        return check(b"stat has a parenthesised command", false);
    };
    let head = text[..open_paren].trim_end();
    let command = &text[open_paren + 1..close_paren];
    let tail: [&str; STAT_FIELDS - 2] = {
        let mut out = [""; STAT_FIELDS - 2];
        let mut count = 0;
        for field in text[close_paren + 1..].split_ascii_whitespace() {
            if count == out.len() {
                break;
            }
            out[count] = field;
            count += 1;
        }
        out
    };
    let total = text[close_paren + 1..].split_ascii_whitespace().count();
    check(b"stat has 52 fields", total == STAT_FIELDS - 2)
        & check(
            b"stat names the process id",
            head.parse::<c_int>().ok() == Some(pid),
        )
        & check(b"stat names the command", command == name)
        & check(
            b"stat state is a Linux state letter",
            tail[0].len() == 1 && "RSDZTtWXxKPI".contains(tail[0]),
        )
        & check(
            b"stat names the parent",
            tail[1].parse::<c_int>().ok() == Some(parent),
        )
}

/// Checks `/proc/<pid>/status`: the name, the ids and the parent that K6 requires.
fn check_status(pid: c_int, name: &str, parent: c_int) -> bool {
    let mut number = [0_u8; 20];
    let digits = decimal(pid as u64, &mut number);
    let mut path_buffer = [0_u8; 64];
    let path = nul_path(&["/proc/", digits, "/status"], &mut path_buffer);
    let mut buffer = [0_u8; 4096];
    let Some(text) = read_text(path, &mut buffer) else {
        return check(b"read /proc/<pid>/status", false);
    };
    let uids = field_of(text, "Uid:").map(|value| value.split_ascii_whitespace().count());
    let gids = field_of(text, "Gid:").map(|value| value.split_ascii_whitespace().count());
    check(
        b"status has the Name: of the process",
        field_of(text, "Name:") == Some(name),
    ) & check(
        b"status has the Pid: of the process",
        field_of(text, "Pid:").and_then(|v| v.parse::<c_int>().ok()) == Some(pid),
    ) & check(
        b"status has the PPid: of the parent",
        field_of(text, "PPid:").and_then(|v| v.parse::<c_int>().ok()) == Some(parent),
    ) & check(b"status has four Uid: values", uids == Some(4))
        & check(b"status has four Gid: values", gids == Some(4))
        & check(
            b"status has a Threads: count",
            field_of(text, "Threads:")
                .and_then(|v| v.parse::<u32>().ok())
                .is_some_and(|count| count >= 1),
        )
}

/// Whether the `cmdline` of `pid` is exactly `expected`.
fn cmdline_is(pid: c_int, expected: &[u8]) -> bool {
    let mut number = [0_u8; 20];
    let digits = decimal(pid as u64, &mut number);
    let mut path_buffer = [0_u8; 64];
    let path = nul_path(&["/proc/", digits, "/cmdline"], &mut path_buffer);
    let mut buffer = [0_u8; 256];
    read_file(path, &mut buffer).is_some_and(|length| &buffer[..length] == expected)
}

/// Child A: runs until the fixture kills it. The argument `-contentproc` marks it.
fn child_a_main() -> ! {
    pause(SLEEP_SECONDS, 0);
    // SAFETY: _exit ends the calling child.
    unsafe { _exit(0) }
}

/// Child B: drops to an unprivileged uid, then reads child A's files. Exits 0 when all reads succeed.
fn child_b_main(target: c_int) -> ! {
    // SAFETY: setuid takes an integer and touches no memory.
    unsafe { syscall(SYS_SETUID, USER_UID) };
    let mut number = [0_u8; 20];
    let digits = decimal(target as u64, &mut number);
    let mut path_buffer = [0_u8; 64];
    let cmdline = nul_path(&["/proc/", digits, "/cmdline"], &mut path_buffer);
    let mut buffer = [0_u8; 256];
    let cmdline_ok = read_file(cmdline, &mut buffer).is_some_and(|length| length > 0);
    let mut stat_buffer = [0_u8; 2048];
    let mut stat_path = [0_u8; 64];
    let stat = nul_path(&["/proc/", digits, "/stat"], &mut stat_path);
    let stat_ok = read_text(stat, &mut stat_buffer).is_some_and(|text| text.contains(") "));
    // SAFETY: _exit ends the calling child.
    unsafe { _exit(if cmdline_ok && stat_ok { 0 } else { 1 }) }
}

/// Forks a child that runs `body`. Returns its pid, or -1 when the fork fails.
fn fork_with(body: impl FnOnce() -> !) -> c_int {
    // SAFETY: fork takes no arguments and returns in both processes. The child only calls `body`,
    // which does not return.
    let pid = unsafe { syscall(SYS_FORK, ZERO, ZERO, ZERO, ZERO, ZERO, ZERO) };
    if pid == 0 {
        body();
    }
    pid as c_int
}

/// Forks child A, which execs `/exec-child` with the arguments that `CHILD_CMDLINE` names.
fn fork_child_a() -> c_int {
    let program = c"/exec-child";
    let argument_one = c"/exec-child";
    let argument_two = c"-contentproc";
    let argument_three = c"-childID";
    let argument_four = c"7";
    let argv: [*const c_char; 6] = [
        argument_one.as_ptr(),
        argument_two.as_ptr(),
        argument_three.as_ptr(),
        argument_four.as_ptr(),
        core::ptr::null(),
        core::ptr::null(),
    ];
    let envp: [*const c_char; 1] = [core::ptr::null()];
    fork_with(move || -> ! {
        // SAFETY: The program, argv and envp are NUL-terminated pointers that live for the call.
        // The arrays end in null pointers as execve requires.
        unsafe {
            syscall(
                SYS_EXECVE,
                program.as_ptr(),
                argv.as_ptr(),
                envp.as_ptr(),
            )
        };
        // SAFETY: _exit ends the calling child when execve returns, which means it failed.
        unsafe { _exit(4) }
    })
}

/// Polls `/proc/<pid>/cmdline` until it names the child's arguments, or the polls run out.
fn await_exec(pid: c_int) -> bool {
    for _ in 0..POLLS {
        if cmdline_is(pid, CHILD_CMDLINE) {
            return true;
        }
        pause(0, POLL_NANOSECONDS);
    }
    false
}

/// Reaps `pid` after a SIGKILL. Returns true when it was killed by SIGKILL.
fn reap_killed(pid: c_int) -> bool {
    let mut status: c_int = -1;
    // SAFETY: `status` is a writable c_int for the duration of the call.
    let reaped = unsafe { waitpid(pid, &raw mut status, 0) };
    reaped == pid && status & 0x7f == SIGKILL
}

/// Reaps `pid` after its normal exit. Returns true when it exited with status 0.
fn reap_exited(pid: c_int) -> bool {
    let mut status: c_int = -1;
    // SAFETY: `status` is a writable c_int for the duration of the call.
    let reaped = unsafe { waitpid(pid, &raw mut status, 0) };
    reaped == pid && status == 0
}

/// Checks that `/proc` names `pid` (`present`) or does not.
fn listed_in_proc(pid: c_int, present: bool) -> bool {
    let mut number = [0_u8; 20];
    let digits = decimal(pid as u64, &mut number);
    lists(b"/proc\0", digits) == present
}

#[unsafe(no_mangle)]
extern "C" fn main(argc: c_int, argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    // SAFETY: The kernel passes argv with argc entries, followed by a null pointer. Only the
    // second entry is read, and only when argc is at least two.
    let second = if argc >= 2 && !argv.is_null() {
        unsafe { *argv.add(1) }
    } else {
        core::ptr::null()
    };
    // Child A is exec'd with `-contentproc` as its second argument.
    if !second.is_null() {
        // SAFETY: The second argument is NUL-terminated, and the kernel keeps it alive for the call.
        let argument = unsafe { core::ffi::CStr::from_ptr(second) }.to_bytes();
        if argument == CHILD_ARGUMENT {
            child_a_main();
        }
    }
    // SAFETY: getpid takes no arguments and reads no memory.
    let me = unsafe { getpid() };
    let mounted = check(b"mount procfs at /proc", mount_proc());
    if !mounted {
        say(b"HATOS K27 proc other: FAIL\n");
        // SAFETY: Ends the fixture.
        unsafe { _exit(1) }
    }
    let a = fork_child_a();
    let mut passed = check(b"fork child A", a > 0);
    if a > 0 {
        passed &= check(b"child A runs exec and holds its arguments", await_exec(a));
        passed &= check_stat(a, "exec-child", me);
        passed &= check_status(a, "exec-child", me);
        passed &= check(b"/proc lists child A", listed_in_proc(a, true));
        passed &= check(b"/proc lists this process", listed_in_proc(me, true));
        passed &= check(
            b"this process cmdline is its boot argv /init",
            cmdline_is(me, b"/init\0"),
        );
        let b = fork_with(move || child_b_main(a));
        passed &= check(b"fork child B", b > 0);
        passed &= check(b"child B, uid 1000, reads child A's files", reap_exited(b));
        // SAFETY: kill reads no memory. The pid is child A, which this process forked.
        let sent = unsafe { syscall(SYS_KILL, c_long::from(a), c_long::from(SIGKILL)) } == 0;
        passed &= check(b"SIGKILL is sent to child A", sent);
        passed &= check(b"child A is reaped as killed", reap_killed(a));
        let mut stat_path = [0_u8; 64];
        let mut number = [0_u8; 20];
        let digits = decimal(a as u64, &mut number);
        let stat = nul_path(&["/proc/", digits, "/stat"], &mut stat_path);
        passed &= check(b"a dead process has no stat file", missing(stat));
        let mut status_path = [0_u8; 64];
        let status = nul_path(&["/proc/", digits, "/status"], &mut status_path);
        passed &= check(b"a dead process has no status file", missing(status));
        passed &= check(b"/proc no longer lists the dead process", listed_in_proc(a, false));
    }
    let mut missing_path = [0_u8; 64];
    let missing_stat = nul_path(&["/proc/", "999999", "/stat"], &mut missing_path);
    passed &= check(b"no process 999999 has a stat file", missing(missing_stat));
    if passed {
        say(b"HATOS K27 proc other: PASS\n");
        0
    } else {
        say(b"HATOS K27 proc other: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K27 proc other: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
