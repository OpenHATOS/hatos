//! Synthetic sysfs entries and their metadata.

use super::{DirBacking, FileObject, OpenFile, sd, synthetic_stat};
use crate::{drivers, net};
use alloc::{format, sync::Arc, vec::Vec};
use kernel_core::mount::Loc;
use kernel_core::{
    abi::{Stat, d_type, errno, file_mode},
    vfs::DirEntry,
};

pub(super) fn open(sub: &str, location: &Loc, flags: u32) -> Result<Arc<OpenFile>, i64> {
    let net_entries: &[(&str, u8)] = match (net::has_eth0(), net::has_wlan0()) {
        (true, true) => &[
            ("lo", d_type::DT_DIR),
            ("eth0", d_type::DT_DIR),
            ("wlan0", d_type::DT_DIR),
        ],
        (true, false) => &[("lo", d_type::DT_DIR), ("eth0", d_type::DT_DIR)],
        (false, true) => &[("lo", d_type::DT_DIR), ("wlan0", d_type::DT_DIR)],
        (false, false) => &[("lo", d_type::DT_DIR)],
    };
    let classes = [
        ("thermal", d_type::DT_DIR),
        ("net", d_type::DT_DIR),
        ("block", d_type::DT_DIR),
        ("input", d_type::DT_DIR),
    ];
    let class_entries = &classes[..if drivers::hid::is_enabled() { 4 } else { 3 }];
    let dir_entries: Option<&[(&str, u8)]> = match sub {
        "/" => Some(&[("class", d_type::DT_DIR)]),
        "/class" => Some(class_entries),
        "/class/net" => Some(net_entries),
        "/class/net/lo" => Some(&[]),
        "/class/net/eth0" if net::has_eth0() => Some(&[]),
        "/class/net/wlan0" if net::has_wlan0() => Some(&[]),
        "/class/input" if drivers::hid::is_enabled() => Some(&[
            ("event0", d_type::DT_DIR),
            ("event1", d_type::DT_DIR),
            ("event2", d_type::DT_DIR),
        ]),
        "/class/input/event0" | "/class/input/event1" | "/class/input/event2"
            if drivers::hid::is_enabled() =>
        {
            Some(&[("device", d_type::DT_DIR)])
        }
        "/class/input/event0/device"
        | "/class/input/event1/device"
        | "/class/input/event2/device"
            if drivers::hid::is_enabled() =>
        {
            Some(&[("name", d_type::DT_REG)])
        }
        "/class/thermal" => Some(&[("thermal_zone0", d_type::DT_DIR)]),
        "/class/thermal/thermal_zone0" => {
            Some(&[("type", d_type::DT_REG), ("temp", d_type::DT_REG)])
        }
        _ => None,
    };
    if let Some(items) = dir_entries {
        let mut entries = Vec::with_capacity(items.len() + 2);
        entries.push(DirEntry {
            ino: 1,
            name: ".".into(),
            kind: d_type::DT_DIR,
        });
        entries.push(DirEntry {
            ino: 1,
            name: "..".into(),
            kind: d_type::DT_DIR,
        });
        for (idx, &(name, kind)) in items.iter().enumerate() {
            entries.push(DirEntry {
                ino: (idx + 2) as u64,
                name: name.into(),
                kind,
            });
        }
        return Ok(OpenFile::new(
            FileObject::Dir {
                entries,
                index: 0,
                stat: synthetic_stat(1, 4, file_mode::S_IFDIR | 0o555, 0),
                location: location.clone(),
                backing: DirBacking::Synthetic,
            },
            flags,
        ));
    }
    let (ino, data) = synthetic_file_content(sub)?;
    let stat = synthetic_stat(ino, 4, file_mode::S_IFREG | 0o444, data.len());
    Ok(OpenFile::new(
        FileObject::SyntheticFile {
            data,
            offset: 0,
            stat,
        },
        flags,
    ))
}

fn synthetic_file_content(sub: &str) -> Result<(u64, Vec<u8>), i64> {
    match sub {
        "/class/thermal/thermal_zone0/type" => Ok((20, b"cpu-thermal\n".to_vec())),
        "/class/thermal/thermal_zone0/temp" => {
            let temp = drivers::mailbox::get_temperature_millicelsius().unwrap_or(25_000);
            Ok((21, format!("{temp}\n").into_bytes()))
        }
        other => {
            let Some(index) = input_name_index(other) else {
                return Err(-errno::ENOENT);
            };
            Ok((
                22 + u64::from(index),
                format!("{}\n", drivers::hid::device_name(index).unwrap_or("input")).into_bytes(),
            ))
        }
    }
}

pub(super) fn stat(sub: &str) -> Result<Stat, i64> {
    match sub {
        _ if sd::is_sys_path(sub) => sd::stat_sys(sub),
        "/"
        | "/class"
        | "/class/net"
        | "/class/net/lo"
        | "/class/thermal"
        | "/class/thermal/thermal_zone0" => Ok(synthetic_stat(1, 4, file_mode::S_IFDIR | 0o555, 0)),
        "/class/net/eth0" if net::has_eth0() => {
            Ok(synthetic_stat(2, 4, file_mode::S_IFDIR | 0o555, 0))
        }
        "/class/net/wlan0" if net::has_wlan0() => {
            Ok(synthetic_stat(4, 4, file_mode::S_IFDIR | 0o555, 0))
        }
        "/class/input"
        | "/class/input/event0"
        | "/class/input/event1"
        | "/class/input/event2"
        | "/class/input/event0/device"
        | "/class/input/event1/device"
        | "/class/input/event2/device"
            if drivers::hid::is_enabled() =>
        {
            Ok(synthetic_stat(3, 4, file_mode::S_IFDIR | 0o555, 0))
        }
        "/class/thermal/thermal_zone0/type" => {
            Ok(synthetic_stat(20, 4, file_mode::S_IFREG | 0o444, 12))
        }
        "/class/thermal/thermal_zone0/temp" => {
            Ok(synthetic_stat(21, 4, file_mode::S_IFREG | 0o444, 6))
        }
        other => {
            let Some(index) = input_name_index(other) else {
                return Err(-errno::ENOENT);
            };
            Ok(synthetic_stat(
                22 + u64::from(index),
                4,
                file_mode::S_IFREG | 0o444,
                drivers::hid::device_name(index).map_or(0, |s| s.len() + 1),
            ))
        }
    }
}

fn input_name_index(sub: &str) -> Option<u8> {
    if !drivers::hid::is_enabled() {
        return None;
    }
    match sub {
        "/class/input/event0/device/name" => Some(0),
        "/class/input/event1/device/name" => Some(1),
        "/class/input/event2/device/name" => Some(2),
        _ => None,
    }
}
