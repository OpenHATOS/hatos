//! Per-process files under `/proc/self` (contract K6), and `/proc/self/fd/N` (contract K4).
//!
//! `/proc/self` names the calling process, so these files cannot be fixed when the proc
//! filesystem is mounted. `fs.rs` recognises the paths that name a descriptor or a thread
//! before it looks them up. For the other files it writes the current text into the file at
//! open, as it does for `/proc/net/ip`. The text itself comes from `kernel_core::procfs`.
//!
//! Contract K27: `/proc/<pid>/stat`, `status` and `cmdline` for another live process are generated
//! the same way. `fs.rs` makes the `/proc/<pid>` directories match the live processes first.

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};
use kernel_core::{
    abi::d_type,
    procfs::{self, Facts, Mapping, descriptor_number, task_id},
    vfs::DirEntry,
};

use super::user::{MappedRange, ProcessInfo};

/// The `comm` bytes of a process up to the first NUL, as text.
fn command(comm: &[u8; 16]) -> &str {
    let end = comm
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(comm.len());
    core::str::from_utf8(&comm[..end]).unwrap_or("")
}

/// The mapped ranges of the caller, in the form `/proc/self/maps` prints.
fn mappings(ranges: &[MappedRange]) -> Vec<Mapping<'static>> {
    ranges
        .iter()
        .map(|range| Mapping {
            start: range.start,
            end: range.end,
            protection: u8::try_from(range.prot & 7).unwrap_or(0),
            shared: range.shared,
            offset: range.offset,
            path: "",
        })
        .collect()
}

/// The text of `/proc/self/stat`, `/proc/self/status`, `/proc/self/maps` and
/// `/proc/self/task/<tid>/stat` for the calling thread, with `open_files` open descriptors.
fn process_text(node: &str, open_files: u32) -> Option<String> {
    // Only the four names below are generated, so other proc files pay nothing here.
    let thread = node
        .strip_prefix("/self/task/")
        .and_then(|rest| rest.strip_suffix("/stat"))
        .and_then(|tid| tid.parse::<i32>().ok());
    if thread.is_none()
        && !matches!(
            node,
            "/self/stat" | "/self/status" | "/self/maps" | "/self/comm"
        )
    {
        return None;
    }
    let info: ProcessInfo = super::user::process_info();
    let ranges = super::user::mapped_ranges();
    let vsize = ranges.iter().map(|range| range.end - range.start).sum();
    let comm = command(&info.comm);
    let credentials = info.credentials;
    let facts = |pid: i32| Facts {
        pid,
        tgid: info.tgid,
        parent: info.parent,
        comm,
        state: 'R',
        threads: u32::try_from(info.threads.len()).unwrap_or(u32::MAX),
        vsize_bytes: vsize,
        uids: [
            credentials.uid,
            credentials.euid,
            credentials.suid,
            credentials.fsuid,
        ],
        gids: [
            credentials.gid,
            credentials.egid,
            credentials.sgid,
            credentials.fsgid,
        ],
        open_files,
        cap_effective: credentials.caps_effective,
        cap_permitted: credentials.caps_permitted,
        no_new_privs: info.no_new_privileges,
    };
    match node {
        "/self/stat" => Some(procfs::stat_text(&facts(info.tgid))),
        "/self/status" => Some(procfs::status_text(&facts(info.tgid))),
        "/self/maps" => Some(procfs::maps_text(&mappings(&ranges))),
        "/self/comm" => Some(procfs::comm_text(comm)),
        // Only the calling thread has a stat file: an exited thread's directory is removed.
        _ => (thread? == info.tid).then(|| procfs::stat_text(&facts(info.tid))),
    }
}

/// The process and name of `/self/uid_map`, `/<pid>/gid_map` and the like: the files that show and
/// set the user namespace (ADR 0011). `/self` is the caller.
pub(super) fn namespace_file(node: &str) -> Option<(i32, &str)> {
    let (name, file) = node.strip_prefix('/')?.split_once('/')?;
    if !matches!(file, "uid_map" | "gid_map" | "setgroups") {
        return None;
    }
    let pid = if name == "self" {
        super::user::current_pid()
    } else {
        procfs::pid_of_name(name)?
    };
    Some((pid, file))
}

/// The text of `/<pid>/stat`, `/<pid>/status` or `/<pid>/cmdline` for a live process `pid` (contract
/// K27). The caller's own `stat` and `status` come from the same facts as `/proc/self`. Another
/// process has no address space that HATOS reports (its `VmSize` is zero), and no open-descriptor
/// count (`FDSize` is zero), and it is in state `S`.
fn numbered_text(pid: i32, file: &str, open_files: u32) -> Option<Vec<u8>> {
    if pid == super::user::current_pid() && file != "cmdline" {
        return process_text(&format!("/self/{file}"), open_files).map(String::into_bytes);
    }
    let view = super::user::process_view(pid)?;
    if file == "cmdline" {
        return Some(view.cmdline);
    }
    let comm = command(&view.comm);
    let credentials = view.credentials;
    let facts = procfs::Facts {
        pid,
        tgid: pid,
        parent: view.parent,
        comm,
        state: if view.running { 'R' } else { 'S' },
        threads: view.threads,
        vsize_bytes: 0,
        uids: [
            credentials.uid,
            credentials.euid,
            credentials.suid,
            credentials.fsuid,
        ],
        gids: [
            credentials.gid,
            credentials.egid,
            credentials.sgid,
            credentials.fsgid,
        ],
        open_files: 0,
        cap_effective: credentials.caps_effective,
        cap_permitted: credentials.caps_permitted,
        no_new_privs: view.no_new_privileges,
    };
    let text = if file == "stat" {
        procfs::stat_text(&facts)
    } else {
        procfs::status_text(&facts)
    };
    Some(text.into_bytes())
}

/// The text to write into the generated file at `node`, a path under the root of the proc
/// filesystem. Returns `None` for a file that is not generated here.
pub(super) fn file_text(node: &str, open_files: u32) -> Option<Vec<u8>> {
    let text = match node {
        "/cpuinfo" => procfs::cpuinfo_text(super::processors::count()),
        // Fixed text: the kernel has no FIPS mode (contract K16).
        "/sys/crypto/fips_enabled" => String::from("0\n"),
        "/meminfo" => {
            // The frame pool counts 4 KiB frames.
            let (total, used) = super::lazy::usage();
            let kib = |frames: u64| frames * 4;
            procfs::meminfo_text(kib(total), kib(total.saturating_sub(used)))
        }
        _ => {
            if let Some((pid, file)) = namespace_file(node) {
                return super::user::userns_file_text(pid, file).map(String::into_bytes);
            }
            return match procfs::numbered_file(node) {
                Some((pid, file)) => numbered_text(pid, file, open_files),
                None => process_text(node, open_files).map(String::into_bytes),
            };
        }
    };
    Some(text.into_bytes())
}

/// The entries of a generated directory at `node`: `/self/fd` lists the open descriptors, and
/// `/self/task` lists the threads of the caller. Returns `None` for any other directory.
pub(super) fn directory_entries(node: &str, descriptors: &[u64]) -> Option<Vec<DirEntry>> {
    let dots = || {
        [
            DirEntry {
                ino: 1,
                name: String::from("."),
                kind: d_type::DT_DIR,
            },
            DirEntry {
                ino: 1,
                name: String::from(".."),
                kind: d_type::DT_DIR,
            },
        ]
    };
    match node {
        "/self/fd" => {
            let mut entries = Vec::from(dots());
            entries.extend(descriptors.iter().map(|&fd| DirEntry {
                ino: fd + 2,
                name: format!("{fd}"),
                kind: d_type::DT_LNK,
            }));
            Some(entries)
        }
        "/self/task" => {
            let info = super::user::process_info();
            let mut entries = Vec::from(dots());
            entries.extend(info.threads.iter().map(|&tid| DirEntry {
                ino: u64::try_from(tid).unwrap_or(0),
                name: tid.to_string(),
                kind: d_type::DT_DIR,
            }));
            Some(entries)
        }
        _ => None,
    }
}
