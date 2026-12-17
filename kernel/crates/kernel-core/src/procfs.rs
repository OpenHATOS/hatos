//! Linux-compatible text for the SD block devices exposed under procfs and sysfs.

extern crate alloc;

use alloc::{format, string::String};
use core::fmt::Write;

use crate::abi::errno;
use crate::obs::evring::{EventRing, ReadResult, SLOT};
use crate::obs::target::{self, PanicTarget, Source, TargetSources};

pub const MMC_MAJOR: u32 = 179;
pub const MMC_NAMES: [&str; 5] = [
    "mmcblk0",
    "mmcblk0p1",
    "mmcblk0p2",
    "mmcblk0p3",
    "mmcblk0p4",
];

/// Encode the major and minor in the Linux userspace `dev_t` layout.
#[must_use]
pub const fn makedev(major: u32, minor: u32) -> u64 {
    let major = major as u64;
    let minor = minor as u64;
    (minor & 0xff) | ((major & 0xfff) << 8) | ((minor & !0xff) << 12) | ((major & !0xfff) << 32)
}

#[must_use]
pub fn mmc_minor(name: &str) -> Option<u8> {
    MMC_NAMES
        .iter()
        .position(|entry| *entry == name)
        .and_then(|minor| u8::try_from(minor).ok())
}

#[must_use]
pub fn partitions_text(sectors: [Option<u64>; 5]) -> String {
    let mut out = String::from("major minor  #blocks  name\n\n");
    for (minor, (name, size)) in MMC_NAMES.iter().zip(sectors).enumerate() {
        if let Some(sectors) = size {
            let _ = writeln!(out, "{MMC_MAJOR:>4} {minor:>7} {:>10} {name}", sectors / 2);
        }
    }
    out
}

#[must_use]
pub fn sys_block_text(minor: u8, sectors: u64, attr: &str) -> Option<String> {
    match attr {
        "dev" => Some(format!("{MMC_MAJOR}:{minor}\n")),
        "size" => Some(format!("{sectors}\n")),
        "partition" if minor != 0 => Some(format!("{minor}\n")),
        _ => None,
    }
}

/// What `/proc/self/stat`, `/proc/self/task/<tid>/stat` and `/proc/self/status` report about one
/// process or thread (contract K6). A field HATOS cannot supply is written as zero.
pub struct Facts<'a> {
    /// Process id for the process files, thread id for a thread's `stat` file.
    pub pid: i32,
    /// Thread group id: the process id of the process that owns the thread.
    pub tgid: i32,
    /// Parent process id.
    pub parent: i32,
    /// Command name, as `comm` holds it.
    pub comm: &'a str,
    /// Threads in the process.
    pub threads: u32,
    /// Bytes of address space the process maps.
    pub vsize_bytes: u64,
    /// Real, effective, saved and filesystem user ids.
    pub uids: [u32; 4],
    /// Real, effective, saved and filesystem group ids.
    pub gids: [u32; 4],
    /// Open descriptors.
    pub open_files: u32,
    /// Effective capability set.
    pub cap_effective: u64,
    /// Permitted capability set.
    pub cap_permitted: u64,
    /// Whether `no_new_privs` is set.
    pub no_new_privs: bool,
}

/// `/proc/<pid>/stat` for a process, or `/proc/self/task/<tid>/stat` for a thread. `state` is the
/// Linux state letter. The 52 fields are in `proc(5)` order; only the pid, command, state,
/// parent, thread count and virtual size are supplied.
#[must_use]
pub fn stat_text(facts: &Facts<'_>, state: char) -> String {
    let mut out = format!("{} ({}) {state} {}", facts.pid, facts.comm, facts.parent);
    // Fields 5 to 52, numbered as proc(5) numbers them.
    for field in 5..=52_u32 {
        let value = match field {
            20 => u64::from(facts.threads),
            23 => facts.vsize_bytes,
            _ => 0,
        };
        let _ = write!(out, " {value}");
    }
    out.push('\n');
    out
}

/// `/proc/self/status`: the lines a process reads for its identity, memory and capabilities.
#[must_use]
pub fn status_text(facts: &Facts<'_>) -> String {
    let ids = |values: [u32; 4]| values.map(|id| format!("{id}")).join("\t");
    let vm_kib = facts.vsize_bytes / 1024;
    let mut out = String::new();
    let _ = writeln!(out, "Name:\t{}", facts.comm);
    let _ = writeln!(out, "State:\tR (running)");
    let _ = writeln!(out, "Tgid:\t{}", facts.tgid);
    let _ = writeln!(out, "Ngid:\t0");
    let _ = writeln!(out, "Pid:\t{}", facts.pid);
    let _ = writeln!(out, "PPid:\t{}", facts.parent);
    let _ = writeln!(out, "TracerPid:\t0");
    let _ = writeln!(out, "Uid:\t{}", ids(facts.uids));
    let _ = writeln!(out, "Gid:\t{}", ids(facts.gids));
    let _ = writeln!(out, "FDSize:\t{}", facts.open_files);
    let _ = writeln!(out, "Groups:\t");
    let _ = writeln!(out, "VmPeak:\t{vm_kib:>8} kB");
    let _ = writeln!(out, "VmSize:\t{vm_kib:>8} kB");
    // Fields HATOS does not track are zero, in Linux order (K6).
    for key in [
        "VmLck", "VmPin", "VmHWM", "VmRSS", "VmData", "VmStk", "VmExe", "VmLib", "VmPTE", "VmSwap",
    ] {
        let _ = writeln!(out, "{key}:\t{:>8} kB", 0);
    }
    let _ = writeln!(out, "Threads:\t{}", facts.threads);
    let _ = writeln!(out, "SigQ:\t0/0");
    for key in ["SigPnd", "ShdPnd", "SigBlk", "SigIgn", "SigCgt"] {
        let _ = writeln!(out, "{key}:\t0000000000000000");
    }
    let _ = writeln!(out, "CapInh:\t0000000000000000");
    let _ = writeln!(out, "CapPrm:\t{:016x}", facts.cap_permitted);
    let _ = writeln!(out, "CapEff:\t{:016x}", facts.cap_effective);
    let _ = writeln!(out, "CapBnd:\t{:016x}", facts.cap_permitted);
    let _ = writeln!(out, "CapAmb:\t0000000000000000");
    let _ = writeln!(out, "NoNewPrivs:\t{}", u8::from(facts.no_new_privs));
    let _ = writeln!(out, "Seccomp:\t0");
    let _ = writeln!(out, "Seccomp_filters:\t0");
    let _ = writeln!(out, "voluntary_ctxt_switches:\t0");
    let _ = writeln!(out, "nonvoluntary_ctxt_switches:\t0");
    out
}

/// One line of `/proc/self/maps`.
pub struct Mapping<'a> {
    /// First address of the mapping.
    pub start: u64,
    /// First address after the mapping.
    pub end: u64,
    /// The `PROT_READ`, `PROT_WRITE` and `PROT_EXEC` bits of the mapping.
    pub protection: u8,
    /// Shared (`s`) rather than private (`p`).
    pub shared: bool,
    /// Offset into the object that the mapping shows.
    pub offset: u64,
    /// Pathname, or empty for an anonymous mapping.
    pub path: &'a str,
}

/// `/proc/self/maps`, one line per mapping in address order, in Linux's column layout: the
/// pathname, when there is one, starts at column 74.
#[must_use]
pub fn maps_text(mappings: &[Mapping<'_>]) -> String {
    const PATH_COLUMN: usize = 73;
    let mut out = String::new();
    for mapping in mappings {
        let flag = |bit: u8, letter: char| {
            if mapping.protection & bit != 0 {
                letter
            } else {
                '-'
            }
        };
        let mut line = format!(
            "{:08x}-{:08x} {}{}{}{} {:08x} 00:00 0",
            mapping.start,
            mapping.end,
            flag(1, 'r'),
            flag(2, 'w'),
            flag(4, 'x'),
            if mapping.shared { 's' } else { 'p' },
            mapping.offset,
        );
        if !mapping.path.is_empty() {
            let padding = PATH_COLUMN.saturating_sub(line.len()).max(1);
            line.extend(core::iter::repeat_n(' ', padding));
            line.push_str(mapping.path);
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// `/proc/meminfo` from the frame pool: `total_kib` and `free_kib`. Keys HATOS does not track
/// are zero.
#[must_use]
pub fn meminfo_text(total_kib: u64, free_kib: u64) -> String {
    let rows = [
        ("MemTotal:", total_kib),
        ("MemFree:", free_kib),
        ("MemAvailable:", free_kib),
        ("Buffers:", 0),
        ("Cached:", 0),
        ("SwapCached:", 0),
        ("Active:", 0),
        ("Inactive:", 0),
        ("Shmem:", 0),
        ("Mapped:", 0),
        ("SwapTotal:", 0),
        ("SwapFree:", 0),
        ("CommitLimit:", 0),
        ("Committed_AS:", 0),
    ];
    let mut out = String::new();
    for (key, value) in rows {
        let _ = writeln!(out, "{key:<16}{value:>8} kB");
    }
    out
}

/// `/proc/cpuinfo` for `cpus` processors. Only the processor number is supplied; the other
/// fields are zero.
#[must_use]
pub fn cpuinfo_text(cpus: usize) -> String {
    let mut out = String::new();
    for cpu in 0..cpus {
        let _ = write!(
            out,
            "processor\t: {cpu}\nphysical id\t: 0\nsiblings\t: 1\ncore id\t\t: {cpu}\ncpu cores\t: 1\ncpu MHz\t\t: 0.000\ncache size\t: 0 KB\nflags\t\t:\n\n",
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sysfs_fields_use_sector_counts_and_linux_device_numbers() {
        assert_eq!(makedev(MMC_MAJOR, 2), 0xb302);
        assert_eq!(makedev(0x1234, 0x5678), 0x1000_0562_3478);
        assert_eq!(mmc_minor("mmcblk0p2"), Some(2));
        assert_eq!(mmc_minor("mmcblk0p02"), None);
        assert_eq!(sys_block_text(2, 8192, "dev").as_deref(), Some("179:2\n"));
        assert_eq!(sys_block_text(2, 8192, "size").as_deref(), Some("8192\n"));
        assert_eq!(sys_block_text(2, 8192, "partition").as_deref(), Some("2\n"));
        assert_eq!(sys_block_text(0, 8192, "partition"), None);
    }

    #[test]
    fn proc_lists_only_existing_partitions_and_uses_kib() {
        assert_eq!(
            partitions_text([Some(1024), None, Some(255), None, None]),
            "major minor  #blocks  name\n\n 179       0        512 mmcblk0\n 179       2        127 mmcblk0p2\n"
        );
    }
}

/// The part of `path` after `/proc/self/`, or after `/proc/<pid>/` when `pid` is the calling
/// process. Returns `None` for any other path.
#[must_use]
pub fn own_suffix(path: &str, pid: i32) -> Option<&str> {
    let rest = path.strip_prefix("/proc/")?;
    let (process, suffix) = rest.split_once('/')?;
    let own =
        process == "self" || (all_digits(process) && process.parse::<i32>().ok() == Some(pid));
    own.then_some(suffix)
}

fn all_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// The descriptor number N of `/proc/self/fd/N`, or `None` for any other path.
#[must_use]
pub fn descriptor_number(path: &str, pid: i32) -> Option<u64> {
    let digits = own_suffix(path, pid)?.strip_prefix("fd/")?;
    if !all_digits(digits) {
        return None;
    }
    digits.parse().ok()
}

/// The thread id named by a path under `/proc/self/task/<tid>`, or `None` for any other path.
#[must_use]
pub fn task_id(path: &str, pid: i32) -> Option<i32> {
    let rest = own_suffix(path, pid)?.strip_prefix("task/")?;
    let digits = rest.split('/').next()?;
    if !all_digits(digits) {
        return None;
    }
    digits.parse().ok()
}

#[cfg(test)]
mod process_info_tests {
    use super::*;

    fn facts() -> Facts<'static> {
        Facts {
            pid: 42,
            tgid: 42,
            parent: 7,
            comm: "init",
            threads: 3,
            vsize_bytes: 8192 * 1024,
            uids: [0, 0, 0, 0],
            gids: [100, 100, 100, 100],
            open_files: 5,
            cap_effective: 0x3f,
            cap_permitted: 0x3f,
            no_new_privs: true,
        }
    }

    #[test]
    fn stat_has_52_linux_fields_with_supplied_values_in_place() {
        let text = stat_text(&facts(), 'R');
        let close = text.rfind(')').expect("command is parenthesised");
        assert!(text.starts_with("42 (init) R 7 "));
        let tail: Vec<&str> = text[close + 1..].split_ascii_whitespace().collect();
        // Fields 3 to 52 follow the command: 50 values.
        assert_eq!(tail.len(), 50);
        assert_eq!(tail[0], "R");
        assert_eq!(tail[1], "7", "field 4 is the parent");
        assert_eq!(tail[17], "3", "field 20 is num_threads");
        assert_eq!(tail[20], "8388608", "field 23 is vsize in bytes");
        // Every other field is zero: HATOS does not supply it (K6).
        for (index, value) in tail.iter().enumerate().skip(2) {
            if index != 17 && index != 20 {
                assert_eq!(*value, "0", "field {} is zero", index + 3);
            }
        }
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn thread_stat_names_the_thread_id() {
        let mut thread = facts();
        thread.pid = 43;
        assert!(stat_text(&thread, 'S').starts_with("43 (init) S 7 "));
    }

    #[test]
    fn status_has_the_lines_a_process_reads() {
        let text = status_text(&facts());
        let line = |key: &str| text.lines().find_map(|line| line.strip_prefix(key));
        assert_eq!(line("Name:\t"), Some("init"));
        assert_eq!(line("Pid:\t"), Some("42"));
        assert_eq!(line("Tgid:\t"), Some("42"));
        assert_eq!(line("PPid:\t"), Some("7"));
        assert_eq!(line("Uid:\t"), Some("0\t0\t0\t0"));
        assert_eq!(line("Gid:\t"), Some("100\t100\t100\t100"));
        assert_eq!(line("Threads:\t"), Some("3"));
        assert_eq!(line("VmSize:\t"), Some("    8192 kB"));
        assert_eq!(line("NoNewPrivs:\t"), Some("1"));
        assert_eq!(line("CapEff:\t"), Some("000000000000003f"));
        assert_eq!(line("Seccomp:\t"), Some("0"));
        // Every key that HATOS does not track is present with a zero value (K6).
        assert_eq!(
            line("VmRSS:\t").and_then(|v| v.split_whitespace().next()),
            Some("0")
        );
        assert_eq!(line("SigPnd:\t"), Some("0000000000000000"));
        assert_eq!(line("voluntary_ctxt_switches:\t"), Some("0"));
    }

    #[test]
    fn maps_lines_use_linux_columns_and_protections() {
        let text = maps_text(&[
            Mapping {
                start: 0x7ffd_0000,
                end: 0x7ffd_2000,
                protection: 3,
                shared: false,
                offset: 0,
                path: "[stack]",
            },
            Mapping {
                start: 0x1000_0000,
                end: 0x1000_1000,
                protection: 3,
                shared: true,
                offset: 0x2000,
                path: "",
            },
        ]);
        let mut lines = text.lines();
        let stack = lines.next().unwrap();
        assert!(stack.starts_with("7ffd0000-7ffd2000 rw-p 00000000 00:00 0 "));
        assert!(stack.ends_with("[stack]"));
        assert_eq!(stack.find("[stack]"), Some(73));
        assert_eq!(
            lines.next(),
            Some("10000000-10001000 rw-s 00002000 00:00 0")
        );
        assert_eq!(lines.next(), None);
    }

    #[test]
    fn meminfo_reports_kib_rows_and_zero_for_untracked_keys() {
        let text = meminfo_text(1_048_576, 262_144);
        let row = |key: &str| {
            text.lines()
                .find(|line| line.starts_with(key))
                .map(str::to_owned)
        };
        assert_eq!(
            row("MemTotal:").as_deref(),
            Some("MemTotal:        1048576 kB")
        );
        assert_eq!(
            row("MemFree:").as_deref(),
            Some("MemFree:          262144 kB")
        );
        assert_eq!(
            row("MemAvailable:").as_deref(),
            Some("MemAvailable:     262144 kB")
        );
        assert_eq!(
            row("SwapTotal:").as_deref(),
            Some("SwapTotal:             0 kB")
        );
        for line in text.lines() {
            assert!(line.ends_with(" kB"), "{line}");
        }
    }

    #[test]
    fn cpuinfo_starts_each_processor_with_its_number() {
        let text = cpuinfo_text(2);
        assert!(text.starts_with("processor\t: 0\n"));
        assert!(text.contains("\nprocessor\t: 1\n"));
        assert_eq!(cpuinfo_text(0), "");
    }
}

#[cfg(test)]
mod proc_path_tests {
    use super::*;

    #[test]
    fn descriptor_paths_name_the_caller_only() {
        assert_eq!(descriptor_number("/proc/self/fd/3", 42), Some(3));
        assert_eq!(descriptor_number("/proc/42/fd/12", 42), Some(12));
        assert_eq!(descriptor_number("/proc/7/fd/3", 42), None);
        assert_eq!(descriptor_number("/proc/self/fd/", 42), None);
        assert_eq!(descriptor_number("/proc/self/fd/3x", 42), None);
        assert_eq!(descriptor_number("/proc/self/fd/-1", 42), None);
        assert_eq!(descriptor_number("/proc/self/fd", 42), None);
        assert_eq!(descriptor_number("/proc/self/stat", 42), None);
    }

    #[test]
    fn task_paths_name_a_thread_id() {
        assert_eq!(task_id("/proc/self/task/42/stat", 42), Some(42));
        assert_eq!(task_id("/proc/self/task/43", 42), Some(43));
        assert_eq!(task_id("/proc/self/task", 42), None);
        assert_eq!(task_id("/proc/self/task/4x/stat", 42), None);
        assert_eq!(task_id("/proc/9/task/9/stat", 42), None);
        assert_eq!(task_id("/proc/cpuinfo", 42), None);
    }
}

/// Longest text accepted by one write to `/proc/hatos/panic-target`.
pub const PANIC_TARGET_MAX: usize = 256;

/// Apply one write to `/proc/hatos/panic-target`: `ip=a.b.c.d` and `port=N`
/// lines in the [`crate::obs::target::from_file`] format.
///
/// The whole target must arrive in one write. A valid one becomes the
/// [`Source::File`] value; the result is the target now in effect, which
/// stays the command-line value when there is one. Invalid text changes
/// nothing, and there is no way to clear the file value once set: write a
/// new target to replace it (it lasts until the next boot).
///
/// # Errors
/// `-EINVAL` for text that is longer than [`PANIC_TARGET_MAX`], is not UTF-8
/// or does not hold a valid target.
pub fn panic_target_write(
    sources: &TargetSources,
    data: &[u8],
) -> Result<Option<PanicTarget>, i64> {
    if data.len() > PANIC_TARGET_MAX {
        return Err(-errno::EINVAL);
    }
    let text = core::str::from_utf8(data).map_err(|_| -errno::EINVAL)?;
    let target = target::from_file(text).ok_or(-errno::EINVAL)?;
    sources.set(Source::File, Some(target));
    Ok(sources.effective())
}

/// The sequence a new reader of `/proc/hatos/events` starts at: the oldest
/// record the ring can still hold.
#[must_use]
pub fn events_start<const N: usize>(ring: &EventRing<N>) -> u64 {
    ring.head().saturating_sub(ring_len::<N>())
}

const fn ring_len<const N: usize>() -> u64 {
    // `usize` is at most 64 bits on every supported target.
    N as u64
}

/// Copy `bytes` into `out`, ending with a newline, or `-EINVAL` if it does
/// not fit.
fn put_line(out: &mut [u8], bytes: &[u8]) -> Result<usize, i64> {
    let newline = usize::from(!bytes.ends_with(b"\n"));
    let n = bytes.len() + newline;
    let dst = out.get_mut(..n).ok_or(-errno::EINVAL)?;
    dst[..bytes.len()].copy_from_slice(bytes);
    if newline == 1 {
        dst[bytes.len()] = b'\n';
    }
    Ok(n)
}

/// Whether a reader at `cursor` has something to read (`POLLIN`): a record
/// or a `# lost N` line. A record still being written also counts, so a read
/// right after can return 0 once; the next read gets it.
#[must_use]
pub fn events_pending<const N: usize>(ring: &EventRing<N>, cursor: u64) -> bool {
    cursor < ring.head()
}

/// One read of `/proc/hatos/events` for a reader at `cursor`.
///
/// Returns one record, always ending in a newline, and moves `cursor` past
/// it. Records the reader missed (overwritten by newer ones or dropped by
/// the ring) come back first as a single `# lost N` line. Returns 0 when the
/// reader has caught up (or the next record is still being written); a
/// later read returns records pushed since, so a reader follows the ring by
/// reading again.
///
/// # Errors
/// `-EINVAL` when `out` cannot hold the next line; `cursor` does not move.
pub fn read_event<const N: usize>(
    ring: &EventRing<N>,
    cursor: &mut u64,
    out: &mut [u8],
) -> Result<usize, i64> {
    let oldest = events_start(ring);
    let mut next = (*cursor).max(oldest);
    let mut lost = next - *cursor;
    let mut slot = [0u8; SLOT];
    while next < ring.head() {
        match ring.read(next, &mut slot) {
            ReadResult::Ok(len) if lost == 0 => {
                let n = put_line(out, &slot[..len])?;
                *cursor = next + 1;
                return Ok(n);
            }
            ReadResult::Ok(_) => break,
            ReadResult::NotYet if ring.head() <= next + ring_len::<N>() => break,
            // Lost, or a writer stuck long enough for the slot to be reused.
            ReadResult::Lost | ReadResult::NotYet => {
                lost += 1;
                next += 1;
            }
        }
    }
    if lost == 0 {
        return Ok(0);
    }
    let mut line = String::new();
    let _ = writeln!(line, "# lost {lost}");
    let n = put_line(out, line.as_bytes())?;
    *cursor = next;
    Ok(n)
}

#[cfg(test)]
mod hatos_tests {
    use super::*;
    use crate::abi::errno;
    use crate::obs::evring::EventRing;
    use crate::obs::target::{PanicTarget, Source, TargetSources};
    use alloc::vec::Vec;

    const CMDLINE: PanicTarget = PanicTarget {
        ip: [10, 0, 2, 2],
        port: 6600,
    };
    const DHCP: PanicTarget = PanicTarget {
        ip: [10, 0, 3, 1],
        port: 6601,
    };

    #[test]
    fn events_pending_only_with_something_to_read() {
        let ring: EventRing<4> = EventRing::new();
        let mut cursor = events_start(&ring);
        assert!(!events_pending(&ring, cursor));
        ring.push(b"HATOS1 kind=log sev=info\nmsg=a");
        assert!(events_pending(&ring, cursor));
        let mut out = [0u8; 300];
        assert!(read_event(&ring, &mut cursor, &mut out).unwrap() > 0);
        assert!(!events_pending(&ring, cursor));
        // A reader that fell behind has a `# lost N` line to read.
        for _ in 0..6 {
            ring.push(b"HATOS1 kind=log sev=info\nmsg=b");
        }
        assert!(events_pending(&ring, cursor));
    }

    #[test]
    fn procfs_write_applies_precedence() {
        let sources = TargetSources::new();
        sources.set(Source::Dhcp, Some(DHCP));
        let file = PanicTarget {
            ip: [192, 168, 1, 199],
            port: 6602,
        };
        // The file beats DHCP.
        assert_eq!(
            panic_target_write(&sources, b"ip=192.168.1.199\nport=6602\n"),
            Ok(Some(file))
        );
        assert_eq!(sources.get(Source::File), Some(file));
        // A command-line value is not overridden by a later file write.
        sources.set(Source::Cmdline, Some(CMDLINE));
        assert_eq!(
            panic_target_write(&sources, b"ip=192.168.1.200\nport=6603\n"),
            Ok(Some(CMDLINE))
        );
        assert_eq!(sources.effective(), Some(CMDLINE));
        assert_eq!(
            sources.get(Source::File),
            Some(PanicTarget {
                ip: [192, 168, 1, 200],
                port: 6603,
            })
        );
    }

    #[test]
    fn procfs_write_rejects_garbage_and_keeps_old_target() {
        let sources = TargetSources::new();
        let good = b"ip=192.168.1.199\nport=6602\n";
        let kept = panic_target_write(&sources, good).unwrap();
        assert!(kept.is_some());
        let long = [b'#'; PANIC_TARGET_MAX + 1];
        for bad in [
            &b""[..],
            b"garbage",
            b"ip=192.168.1.199\n",
            b"ip=0.0.0.0\nport=6600\n",
            b"ip=192.168.1.199\nport=0\n",
            b"ip=192.168.1.199\nport=\xff\n",
            &long[..],
        ] {
            assert_eq!(panic_target_write(&sources, bad), Err(-errno::EINVAL));
            assert_eq!(sources.effective(), kept);
        }
    }

    fn read_all<const N: usize>(ring: &EventRing<N>, cursor: &mut u64) -> Vec<Vec<u8>> {
        let mut reads = Vec::new();
        let mut buf = [0u8; 512];
        loop {
            let n = read_event(ring, cursor, &mut buf).unwrap();
            if n == 0 {
                return reads;
            }
            reads.push(buf[..n].to_vec());
        }
    }

    #[test]
    fn events_read_one_record_per_read_then_follow() {
        let ring: EventRing<4> = EventRing::new();
        ring.push(b"HATOS1 a\nmsg=one");
        ring.push(b"HATOS1 b\nmsg=two\n");
        let mut cursor = 0;
        assert_eq!(
            read_all(&ring, &mut cursor),
            [
                b"HATOS1 a\nmsg=one\n".to_vec(),
                b"HATOS1 b\nmsg=two\n".to_vec()
            ]
        );
        // At the head a read returns 0; a later record is read next.
        ring.push(b"HATOS1 c\n");
        assert_eq!(read_all(&ring, &mut cursor), [b"HATOS1 c\n".to_vec()]);
        assert_eq!(cursor, 3);
    }

    #[test]
    fn events_overwritten_records_read_as_one_lost_line() {
        let ring: EventRing<2> = EventRing::new();
        for i in 0..5u8 {
            ring.push(&[b'A' + i, b'\n']);
        }
        let mut cursor = 0;
        assert_eq!(
            read_all(&ring, &mut cursor),
            [b"# lost 3\n".to_vec(), b"D\n".to_vec(), b"E\n".to_vec()]
        );
    }

    #[test]
    fn events_start_at_the_oldest_record_kept() {
        let ring: EventRing<2> = EventRing::new();
        for i in 0..3u8 {
            ring.push(&[b'A' + i]);
        }
        let mut cursor = events_start(&ring);
        assert_eq!(
            read_all(&ring, &mut cursor),
            [b"B\n".to_vec(), b"C\n".to_vec()]
        );
    }

    #[test]
    fn events_short_buffer_is_einval_and_keeps_the_record() {
        let ring: EventRing<2> = EventRing::new();
        ring.push(b"HATOS1 long record");
        let mut cursor = 0;
        let mut small = [0u8; 4];
        assert_eq!(
            read_event(&ring, &mut cursor, &mut small),
            Err(-errno::EINVAL)
        );
        assert_eq!(cursor, 0);
        let mut big = [0u8; 64];
        assert_eq!(read_event(&ring, &mut cursor, &mut big), Ok(19));
        let ring: EventRing<1> = EventRing::new();
        ring.push(b"x");
        ring.push(b"y");
        let mut cursor = 0;
        assert_eq!(
            read_event(&ring, &mut cursor, &mut small),
            Err(-errno::EINVAL)
        );
        assert_eq!(
            read_all(&ring, &mut cursor),
            [b"# lost 1\n".to_vec(), b"y\n".to_vec()]
        );
    }
}
