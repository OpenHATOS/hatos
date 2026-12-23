//! Linux-compatible text for the SD block devices exposed under procfs and sysfs.

extern crate alloc;

use alloc::{format, string::String, vec::Vec};
use core::fmt::Write;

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

/// IPv4 interface configuration used to render Linux-compatible `/proc/net/route` rows (#554).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteEntry<'a> {
    /// Interface name (for example `"eth0"` or `"wlan0"`).
    pub iface: &'a str,
    /// Assigned IPv4 address octets.
    pub ip: [u8; 4],
    /// CIDR prefix length (`0..=32`).
    pub prefix_len: u8,
    /// Optional default gateway IPv4 address octets.
    pub gateway: Option<[u8; 4]>,
}

/// Convert a CIDR prefix length (`0..=32`) to an IPv4 netmask in network byte order.
const fn ipv4_prefix_mask(prefix_len: u8) -> [u8; 4] {
    let bits = if prefix_len == 0 {
        0_u32
    } else if prefix_len >= 32 {
        !0_u32
    } else {
        !0_u32 << (32 - prefix_len)
    };
    bits.to_be_bytes()
}

/// Format an IPv4 address as the 8-digit uppercase hex word used in Linux `/proc/net/route`
/// (`u32::from_ne_bytes`, matching Linux's `(__force u32)ip` printed with `%08X`).
const fn ipv4_route_hex(octets: [u8; 4]) -> u32 {
    u32::from_ne_bytes(octets)
}

/// Render Linux-compatible `/proc/net/route` text for `entries` (#554).
///
/// Each configured interface with a non-zero gateway emits a default route (`Flags = 0003`,
/// `RTF_UP | RTF_GATEWAY`), and each interface with `prefix_len > 0` emits its directly connected
/// subnet route (`Flags = 0001`, `RTF_UP`).
#[must_use]
pub fn net_route_text(entries: &[RouteEntry<'_>]) -> String {
    let mut out = String::from(
        "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n",
    );
    for entry in entries {
        if let Some(gw) = entry.gateway
            && gw != [0, 0, 0, 0]
        {
            let _ = writeln!(
                out,
                "{}\t00000000\t{:08X}\t0003\t0\t0\t0\t00000000\t0\t0\t0",
                entry.iface,
                ipv4_route_hex(gw),
            );
        }
        if entry.prefix_len > 0 {
            let mask = ipv4_prefix_mask(entry.prefix_len);
            let network = [
                entry.ip[0] & mask[0],
                entry.ip[1] & mask[1],
                entry.ip[2] & mask[2],
                entry.ip[3] & mask[3],
            ];
            let _ = writeln!(
                out,
                "{}\t{:08X}\t00000000\t0001\t0\t0\t0\t{:08X}\t0\t0\t0",
                entry.iface,
                ipv4_route_hex(network),
                ipv4_route_hex(mask),
            );
        }
    }
    out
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
    /// The Linux state letter: `R` for the calling process, `S` for another live process, which
    /// HATOS does not track more finely (contract K27).
    pub state: char,
}

/// `/proc/<pid>/stat` for a process, or `/proc/self/task/<tid>/stat` for a thread, with the state
/// letter from `facts`. The 52 fields are in `proc(5)` order; only the pid, command, state,
/// parent, thread count and virtual size are supplied.
#[must_use]
pub fn stat_text(facts: &Facts<'_>) -> String {
    let mut out = format!(
        "{} ({}) {} {}",
        facts.pid, facts.comm, facts.state, facts.parent
    );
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

/// The `State:` text of `/proc/<pid>/status` for a state letter.
fn state_name(state: char) -> String {
    match state {
        'R' => String::from("R (running)"),
        'S' => String::from("S (sleeping)"),
        other => format!("{other}"),
    }
}

/// `/proc/self/status`: the lines a process reads for its identity, memory and capabilities.
#[must_use]
pub fn status_text(facts: &Facts<'_>) -> String {
    let ids = |values: [u32; 4]| values.map(|id| format!("{id}")).join("\t");
    let vm_kib = facts.vsize_bytes / 1024;
    let mut out = String::new();
    let _ = writeln!(out, "Name:\t{}", facts.comm);
    let _ = writeln!(out, "State:\t{}", state_name(facts.state));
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

/// The text of `/proc/self/comm`: the thread name, then a newline.
#[must_use]
pub fn comm_text(comm: &str) -> String {
    format!("{comm}\n")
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

/// Longest `cmdline` HATOS returns, in bytes (contract K27). A longer argument vector is cut
/// here, so the file is never longer than one page.
pub const CMDLINE_LIMIT: usize = 4096;

/// The text of `/proc/<pid>/cmdline`: each argument followed by a NUL byte, cut at
/// [`CMDLINE_LIMIT`] bytes (contract K27).
#[must_use]
pub fn cmdline_bytes<I, S>(args: I) -> Vec<u8>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out = Vec::new();
    for arg in args {
        out.extend_from_slice(arg.as_ref().as_bytes());
        out.push(0);
        if out.len() >= CMDLINE_LIMIT {
            break;
        }
    }
    out.truncate(CMDLINE_LIMIT);
    out
}

/// The pid that a directory name under `/proc` stands for: a positive number written without
/// leading zeros. Any other name, such as `self` or `cpuinfo`, returns `None` (contract K27).
#[must_use]
pub fn pid_of_name(name: &str) -> Option<i32> {
    if !all_digits(name) || name.starts_with('0') {
        return None;
    }
    name.parse::<i32>().ok()
}

/// The pid and file name of `/proc/<pid>/stat`, `status` or `cmdline`, for a process other
/// than the caller's own files (contract K27). `path` is relative to the proc root, as the
/// generated-file lookup names it. Returns `None` for any other path.
#[must_use]
pub fn numbered_file(path: &str) -> Option<(i32, &str)> {
    let (name, file) = path.strip_prefix('/')?.split_once('/')?;
    let pid = pid_of_name(name)?;
    matches!(file, "stat" | "status" | "cmdline").then_some((pid, file))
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
            state: 'R',
        }
    }

    #[test]
    fn stat_has_52_linux_fields_with_supplied_values_in_place() {
        let text = stat_text(&facts());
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
        thread.state = 'S';
        assert!(stat_text(&thread).starts_with("43 (init) S 7 "));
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

#[cfg(test)]
mod k21_tests {
    use super::*;

    #[test]
    fn comm_file_is_the_name_and_a_newline() {
        assert_eq!(comm_text("fx"), "fx\n");
        assert_eq!(comm_text("init"), "init\n");
    }
}

#[cfg(test)]
mod other_process_tests {
    //! Contract K27: `/proc/<pid>/{stat,status,cmdline}` for other live processes.
    use super::*;

    #[test]
    fn numbered_process_files_name_a_pid_and_one_file() {
        assert_eq!(numbered_file("/42/stat"), Some((42, "stat")));
        assert_eq!(numbered_file("/42/status"), Some((42, "status")));
        assert_eq!(numbered_file("/42/cmdline"), Some((42, "cmdline")));
        assert_eq!(numbered_file("/0/stat"), None, "no process has pid 0");
        assert_eq!(
            numbered_file("/042/stat"),
            None,
            "pids are written without leading zeros"
        );
        assert_eq!(numbered_file("/self/stat"), None);
        assert_eq!(numbered_file("/42"), None);
        assert_eq!(numbered_file("/42/fd/3"), None);
        assert_eq!(
            numbered_file("/42/maps"),
            None,
            "maps is not generated for other processes"
        );
        assert_eq!(numbered_file("/4x/stat"), None);
        assert_eq!(
            numbered_file("/cmdline"),
            None,
            "the boot command line is not a process"
        );
    }

    #[test]
    fn process_directory_names_are_canonical_pids() {
        assert_eq!(pid_of_name("42"), Some(42));
        assert_eq!(pid_of_name("1"), Some(1));
        assert_eq!(pid_of_name("self"), None);
        assert_eq!(pid_of_name("0"), None);
        assert_eq!(pid_of_name("042"), None);
        assert_eq!(pid_of_name("cpuinfo"), None);
        assert_eq!(pid_of_name(""), None);
    }

    #[test]
    fn cmdline_is_each_argument_followed_by_a_nul() {
        assert_eq!(
            cmdline_bytes(["/init", "-contentproc", "7"]),
            "/init\0-contentproc\x007\0".as_bytes().to_vec()
        );
        assert_eq!(cmdline_bytes(core::iter::empty::<&str>()), Vec::<u8>::new());
        assert_eq!(cmdline_bytes([""]), vec![0]);
    }

    #[test]
    fn cmdline_keeps_the_first_bytes_up_to_the_documented_bound() {
        assert_eq!(CMDLINE_LIMIT, 4096, "contract K27 documents this bound");
        let long = "a".repeat(CMDLINE_LIMIT);
        let bytes = cmdline_bytes([long.as_str(), "b"]);
        assert_eq!(bytes, vec![b'a'; CMDLINE_LIMIT]);
        let short = cmdline_bytes(["ab"]);
        assert_eq!(short, b"ab\0".to_vec());
    }

    fn facts(state: char) -> Facts<'static> {
        Facts {
            pid: 42,
            tgid: 42,
            parent: 7,
            comm: "exec-child",
            threads: 1,
            vsize_bytes: 0,
            uids: [1000, 1000, 1000, 1000],
            gids: [100, 100, 100, 100],
            open_files: 0,
            cap_effective: 0,
            cap_permitted: 0,
            no_new_privs: false,
            state,
        }
    }

    #[test]
    fn stat_of_another_process_names_its_state_parent_and_command() {
        let text = stat_text(&facts('S'));
        assert!(text.starts_with("42 (exec-child) S 7 "), "{text}");
        let close = text.rfind(')').unwrap();
        let tail: Vec<&str> = text[close + 1..].split_ascii_whitespace().collect();
        assert_eq!(tail.len(), 50, "fields 3 to 52");
        assert_eq!(tail[0], "S");
    }

    #[test]
    fn status_names_the_state_the_process_is_in() {
        let sleeping = status_text(&facts('S'));
        assert!(sleeping.contains("State:\tS (sleeping)\n"), "{sleeping}");
        let running = status_text(&facts('R'));
        assert!(running.contains("State:\tR (running)\n"), "{running}");
    }

    #[test]
    fn net_route_text_formats_default_and_connected_routes() {
        let empty = net_route_text(&[]);
        assert_eq!(
            empty,
            "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n"
        );
        let dhcp = net_route_text(&[RouteEntry {
            iface: "eth0",
            ip: [10, 0, 2, 15],
            prefix_len: 24,
            gateway: Some([10, 0, 2, 2]),
        }]);
        let lines: Vec<&str> = dhcp.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("Iface\tDestination\tGateway"));
        assert_eq!(
            lines[1],
            format!(
                "eth0\t00000000\t{:08X}\t0003\t0\t0\t0\t00000000\t0\t0\t0",
                u32::from_ne_bytes([10, 0, 2, 2])
            )
        );
        assert_eq!(
            lines[2],
            format!(
                "eth0\t{:08X}\t00000000\t0001\t0\t0\t0\t{:08X}\t0\t0\t0",
                u32::from_ne_bytes([10, 0, 2, 0]),
                u32::from_ne_bytes([255, 255, 255, 0])
            )
        );
        // Without a gateway (for example QEMU restrict=on) or with an all-zero gateway,
        // only the connected subnet route is emitted.
        let no_gw = net_route_text(&[
            RouteEntry {
                iface: "eth0",
                ip: [10, 0, 2, 15],
                prefix_len: 24,
                gateway: None,
            },
            RouteEntry {
                iface: "wlan0",
                ip: [192, 168, 1, 5],
                prefix_len: 32,
                gateway: Some([0, 0, 0, 0]),
            },
            RouteEntry {
                iface: "eth1",
                ip: [172, 16, 0, 1],
                prefix_len: 0,
                gateway: Some([172, 16, 0, 254]),
            },
        ]);
        let no_gw_lines: Vec<&str> = no_gw.lines().collect();
        assert_eq!(no_gw_lines.len(), 4);
        assert!(no_gw_lines[1].starts_with("eth0\t") && no_gw_lines[1].contains("\t0001\t"));
        assert!(no_gw_lines[2].starts_with("wlan0\t") && no_gw_lines[2].contains("\tFFFFFFFF\t"));
        assert!(
            no_gw_lines[3].starts_with("eth1\t00000000\t") && no_gw_lines[3].contains("\t0003\t")
        );
    }
}
