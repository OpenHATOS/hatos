//! Synthetic procfs entries and their metadata.

use super::{DirBacking, FileObject, OpenFile, sd, synthetic_stat};
use crate::{KERNEL_VERSION, arch, drivers, mm, net, sched};
use alloc::vec::Vec;
use alloc::{format, string::String, sync::Arc};
use core::{fmt::Write, sync::atomic::Ordering};
use kernel_core::mount::Loc;
use kernel_core::{
    abi::{Stat, d_type, errno, file_mode, open_flags},
    vfs::DirEntry,
};

fn generate_proc_bytes(bootargs: &str, sub: &str) -> Option<Vec<u8>> {
    match sub {
        "/cmdline" => Some(format!("{bootargs}\n").into_bytes()),
        "/version" => Some(format!("{KERNEL_VERSION}\n").into_bytes()),
        "/cpuinfo" => {
            let mut out = String::new();
            let count = arch::smp::online_count().max(1);
            for cpu in 0..count {
                let _ = write!(
                    out,
                    "processor\t: {cpu}\nBogoMIPS\t: 125.00\nFeatures\t: fp asimd evtstrm crc32 cpuid\nCPU implementer\t: 0x41\nCPU architecture: 8\nCPU variant\t: 0x0\nCPU part\t: 0xd03\nCPU revision\t: 4\n\n"
                );
            }
            Some(out.into_bytes())
        }
        "/meminfo" => {
            let (total, free) = mm::memory_bytes();
            let total_kb = total / 1024;
            let free_kb = free / 1024;
            Some(
                format!(
                    "MemTotal:       {total_kb:>8} kB\nMemFree:        {free_kb:>8} kB\nMemAvailable:   {free_kb:>8} kB\n{}",
                    mm::swap::meminfo()
                )
                .into_bytes(),
            )
        }
        "/stat" => {
            let total_ticks: u64 = (0..arch::smp::online_count().max(1))
                .map(|c| arch::smp::cpu(c).timer_ticks.load(Ordering::Relaxed))
                .sum();
            let busy = total_ticks / 10;
            let idle = total_ticks.saturating_sub(busy);
            Some(format!("cpu  {busy} 0 0 {idle} 0 0 0 0 0 0\n").into_bytes())
        }
        "/swaps" => Some(mm::swap::proc_swaps().into_bytes()),
        "/uptime" => {
            let ms = drivers::timer::uptime_ns() / 1_000_000;
            let secs = ms / 1000;
            let centis = (ms % 1000) / 10;
            Some(format!("{secs}.{centis:02} {secs}.{centis:02}\n").into_bytes())
        }
        _ => None,
    }
}

#[allow(clippy::too_many_lines)]
pub(super) fn open(
    bootargs: &str,
    sub: &str,
    location: &Loc,
    flags: u32,
) -> Result<Arc<OpenFile>, i64> {
    if sub == "/" {
        let entries = Vec::from([
            DirEntry {
                ino: 1,
                name: ".".into(),
                kind: d_type::DT_DIR,
            },
            DirEntry {
                ino: 1,
                name: "..".into(),
                kind: d_type::DT_DIR,
            },
            DirEntry {
                ino: 2,
                name: "cmdline".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 3,
                name: "version".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 4,
                name: "cpuinfo".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 5,
                name: "meminfo".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 6,
                name: "stat".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 7,
                name: "uptime".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 8,
                name: "net".into(),
                kind: d_type::DT_DIR,
            },
            DirEntry {
                ino: 11,
                name: "audio".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 12,
                name: "storage".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 26,
                name: "swaps".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 25,
                name: "partitions".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 13,
                name: "wifi".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 16,
                name: "thermal".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 17,
                name: "gpio".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 18,
                name: "i2c".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 19,
                name: "spi".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 20,
                name: "bluetooth".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 21,
                name: "usb".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 22,
                name: "v3d".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 23,
                name: "camera".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 24,
                name: "vmstat".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 27,
                name: "hatos".into(),
                kind: d_type::DT_DIR,
            },
        ]);
        return Ok(OpenFile::new(
            FileObject::Dir {
                entries,
                index: 0,
                stat: synthetic_stat(1, 3, file_mode::S_IFDIR | 0o555, 0),
                location: location.clone(),
                backing: DirBacking::Synthetic,
            },
            flags,
        ));
    }
    if sub == "/net" {
        let entries = Vec::from([
            DirEntry {
                ino: 8,
                name: ".".into(),
                kind: d_type::DT_DIR,
            },
            DirEntry {
                ino: 1,
                name: "..".into(),
                kind: d_type::DT_DIR,
            },
            DirEntry {
                ino: 9,
                name: "ip".into(),
                kind: d_type::DT_REG,
            },
        ]);
        return Ok(OpenFile::new(
            FileObject::Dir {
                entries,
                index: 0,
                stat: synthetic_stat(8, 3, file_mode::S_IFDIR | 0o555, 0),
                location: location.clone(),
                backing: DirBacking::Synthetic,
            },
            flags,
        ));
    }
    // HATOS: `/proc/hatos/events`, the kernel event ring, one record per read.
    if sub == "/hatos" {
        let entries = Vec::from([
            DirEntry {
                ino: 27,
                name: ".".into(),
                kind: d_type::DT_DIR,
            },
            DirEntry {
                ino: 1,
                name: "..".into(),
                kind: d_type::DT_DIR,
            },
            DirEntry {
                ino: 28,
                name: "events".into(),
                kind: d_type::DT_REG,
            },
        ]);
        return Ok(OpenFile::new(
            FileObject::Dir {
                entries,
                index: 0,
                stat: synthetic_stat(27, 3, file_mode::S_IFDIR | 0o555, 0),
                location: location.clone(),
                backing: DirBacking::Synthetic,
            },
            flags,
        ));
    }
    if sub == "/hatos/events" {
        if flags & open_flags::O_ACCMODE != open_flags::O_RDONLY {
            return Err(-errno::EACCES);
        }
        return Ok(OpenFile::new(
            FileObject::KernelEvents {
                cursor: crate::obs::events_start(),
            },
            flags,
        ));
    }
    if sub == "/net/ip" {
        let data = net::status_text().into_bytes();
        let stat = synthetic_stat(9, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/audio" {
        let data = drivers::audio::status_text().into_bytes();
        let stat = synthetic_stat(11, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/partitions" {
        let data = sd::partitions_text().into_bytes();
        let stat = synthetic_stat(25, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/storage" {
        let data = drivers::sdhost::status_text().into_bytes();
        let stat = synthetic_stat(12, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/thermal" {
        let data = drivers::thermal::status_text().into_bytes();
        let stat = synthetic_stat(16, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/gpio" {
        let data = drivers::gpio::status_text().into_bytes();
        let stat = synthetic_stat(17, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/i2c" {
        let data = drivers::i2c::status_text().into_bytes();
        let stat = synthetic_stat(18, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/spi" {
        let data = drivers::spi::status_text().into_bytes();
        let stat = synthetic_stat(19, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/bluetooth" {
        let data = drivers::bt_hci::status_text().into_bytes();
        let stat = synthetic_stat(20, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/usb" {
        let data = drivers::usb_storage::usb_status_text().into_bytes();
        let stat = synthetic_stat(21, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/v3d" {
        let data = drivers::v3d::status_text().into_bytes();
        let stat = synthetic_stat(22, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/camera" {
        let data = drivers::camera::status_text().into_bytes();
        let stat = synthetic_stat(23, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/vmstat" {
        let data = crate::mm::vmstat_text().into_bytes();
        let stat = synthetic_stat(24, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    let data = generate_proc_bytes(bootargs, sub).ok_or(-errno::ENOENT)?;
    let stat = synthetic_stat(10, 3, file_mode::S_IFREG | 0o444, data.len());
    Ok(OpenFile::new(
        FileObject::SyntheticFile {
            data,
            offset: 0,
            stat,
        },
        flags,
    ))
}

pub(super) fn is_owner_maps(sub: &str) -> bool {
    if sub == "/self/maps" {
        return true;
    }
    let Some((pid, leaf)) = sub.strip_prefix('/').and_then(|s| s.split_once('/')) else {
        return false;
    };
    leaf == "maps" && pid.parse::<u32>().ok() == Some(sched::current_pid())
}

pub(super) fn mount_table_kind(sub: &str) -> Option<bool> {
    match sub {
        "/mounts" | "/self/mounts" => Some(false),
        "/self/mountinfo" => Some(true),
        _ => {
            let (pid, leaf) = sub.strip_prefix('/')?.split_once('/')?;
            (leaf == "mountinfo" && pid.parse::<u32>().ok()? == sched::current_pid())
                .then_some(true)
        }
    }
}

pub(super) fn root_link_pid(sub: &str) -> Option<u32> {
    let (pid, leaf) = sub.strip_prefix('/')?.split_once('/')?;
    if leaf != "root" {
        return None;
    }
    if pid == "self" {
        Some(sched::current_pid())
    } else {
        pid.parse().ok()
    }
}

fn pid_directory(sub: &str) -> bool {
    sub.strip_prefix('/')
        .and_then(|pid| pid.parse().ok())
        .and_then(sched::task_root)
        .is_some()
}

#[expect(clippy::too_many_lines, reason = "Metadata for each procfs entry")]
pub(super) fn stat(bootargs: &str, sub: &str) -> Result<Stat, i64> {
    if sub == "/" || sub == "/net" || sub == "/self" || pid_directory(sub) {
        Ok(synthetic_stat(1, 3, file_mode::S_IFDIR | 0o555, 0))
    } else if sub == "/hatos" {
        Ok(synthetic_stat(27, 3, file_mode::S_IFDIR | 0o555, 0))
    } else if sub == "/hatos/events" {
        Ok(synthetic_stat(28, 3, file_mode::S_IFREG | 0o444, 0))
    } else if sub == "/self/exe" || root_link_pid(sub).and_then(sched::task_root).is_some() {
        Ok(synthetic_stat(8, 3, file_mode::S_IFLNK | 0o777, 16))
    } else if sub == "/net/ip" {
        let data = net::status_text();
        Ok(synthetic_stat(9, 3, file_mode::S_IFREG | 0o444, data.len()))
    } else if sub == "/audio" {
        let data = drivers::audio::status_text();
        Ok(synthetic_stat(
            11,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ))
    } else if sub == "/partitions" {
        Ok(synthetic_stat(
            25,
            3,
            file_mode::S_IFREG | 0o444,
            sd::partitions_text().len(),
        ))
    } else if sub == "/storage" {
        let data = drivers::sdhost::status_text();
        Ok(synthetic_stat(
            12,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ))
    } else if sub == "/thermal" {
        let data = drivers::thermal::status_text();
        Ok(synthetic_stat(
            16,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ))
    } else if sub == "/gpio" {
        let data = drivers::gpio::status_text();
        Ok(synthetic_stat(
            17,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ))
    } else if sub == "/i2c" {
        let data = drivers::i2c::status_text();
        Ok(synthetic_stat(
            18,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ))
    } else if sub == "/spi" {
        let data = drivers::spi::status_text();
        Ok(synthetic_stat(
            19,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ))
    } else if sub == "/bluetooth" {
        let data = drivers::bt_hci::status_text();
        Ok(synthetic_stat(
            20,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ))
    } else if sub == "/usb" {
        let data = drivers::usb_storage::usb_status_text();
        Ok(synthetic_stat(
            21,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ))
    } else if sub == "/v3d" {
        let data = drivers::v3d::status_text();
        Ok(synthetic_stat(
            22,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ))
    } else if sub == "/camera" {
        let data = drivers::camera::status_text();
        Ok(synthetic_stat(
            23,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ))
    } else if sub == "/vmstat" {
        let data = crate::mm::vmstat_text();
        Ok(synthetic_stat(
            24,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ))
    } else {
        let data = generate_proc_bytes(bootargs, sub).ok_or(-errno::ENOENT)?;
        Ok(synthetic_stat(
            10,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ))
    }
}

pub(super) fn kind_mode(bootargs: &str, sub: &str) -> Result<u32, i64> {
    match sub {
        "/self/stat" | "/wifi" | "/vchiq" | "/video" => Ok(file_mode::S_IFREG | 0o444),
        _ if is_owner_maps(sub) || mount_table_kind(sub).is_some() => {
            Ok(file_mode::S_IFREG | 0o444)
        }
        _ => stat(bootargs, sub).map(|stat| stat.st_mode),
    }
}
