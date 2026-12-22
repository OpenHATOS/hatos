//! Synthetic device nodes and their metadata.

use super::{DirBacking, FileObject, OpenFile, sd, synthetic_stat, update};
use crate::{drivers, ipc};
use alloc::{format, sync::Arc, vec::Vec};
use kernel_core::mount::Loc;
use kernel_core::{
    abi::{Stat, d_type, errno, file_mode},
    vfs::DirEntry,
};

#[expect(
    clippy::too_many_lines,
    reason = "Flat synthetic /dev device-node dispatch table"
)]
pub(super) fn open(
    sub: &str,
    location: &Loc,
    flags: u32,
    devpts: bool,
) -> Result<Arc<OpenFile>, i64> {
    if let Some(minor) = sd::node_minor(sub) {
        return sd::open_device(minor, flags);
    }
    match sub {
        "/" => {
            let mut entries = Vec::from([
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
                    name: "null".into(),
                    kind: d_type::DT_CHR,
                },
                DirEntry {
                    ino: 3,
                    name: "console".into(),
                    kind: d_type::DT_CHR,
                },
                DirEntry {
                    ino: 4,
                    name: "ttyAMA0".into(),
                    kind: d_type::DT_CHR,
                },
                DirEntry {
                    ino: 5,
                    name: "tty1".into(),
                    kind: d_type::DT_CHR,
                },
                DirEntry {
                    ino: 7,
                    name: "ptmx".into(),
                    kind: d_type::DT_CHR,
                },
                DirEntry {
                    ino: 9,
                    name: "input".into(),
                    kind: d_type::DT_DIR,
                },
            ]);
            if drivers::fb::info().is_some() {
                entries.push(DirEntry {
                    ino: 8,
                    name: "fb0".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::audio::is_ready() {
                entries.push(DirEntry {
                    ino: 10,
                    name: "audio".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::hdmi_audio::is_ready() {
                entries.push(DirEntry {
                    ino: 16,
                    name: "audio-hdmi".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::cyw43::is_ready() {
                entries.push(DirEntry {
                    ino: 11,
                    name: "wifi".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::mmal::is_ready() {
                entries.push(DirEntry {
                    ino: 12,
                    name: "video0".into(),
                    kind: d_type::DT_CHR,
                });
            }
            entries.push(DirEntry {
                ino: 13,
                name: "gpiochip0".into(),
                kind: d_type::DT_CHR,
            });
            if drivers::i2c::is_ready() {
                entries.push(DirEntry {
                    ino: 14,
                    name: "i2c-1".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::spi::is_ready() {
                entries.push(DirEntry {
                    ino: 15,
                    name: "spidev0.0".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::bt_hci::is_ready() {
                entries.push(DirEntry {
                    ino: 17,
                    name: "hci0".into(),
                    kind: d_type::DT_CHR,
                });
            }
            entries.extend(sd::dev_entries());
            entries.push(DirEntry {
                ino: 60,
                name: "watchdog".into(),
                kind: d_type::DT_CHR,
            });
            if update::bootenv_ready() {
                entries.push(DirEntry {
                    ino: 61,
                    name: "hatos-bootenv".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::usb_storage::is_ready() {
                entries.push(DirEntry {
                    ino: 18,
                    name: "sda".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::usb_audio::is_ready() {
                entries.push(DirEntry {
                    ino: 19,
                    name: "audio-usb".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::v3d::is_ready() {
                entries.push(DirEntry {
                    ino: 22,
                    name: "v3d".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::camera::is_ready() {
                entries.push(DirEntry {
                    ino: 23,
                    name: "camera0".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if devpts {
                entries.push(DirEntry {
                    ino: 6,
                    name: "pts".into(),
                    kind: d_type::DT_DIR,
                });
            }
            Ok(OpenFile::new(
                FileObject::Dir {
                    entries,
                    index: 0,
                    stat: synthetic_stat(1, 5, file_mode::S_IFDIR | 0o755, 0),
                    location: location.clone(),
                    backing: DirBacking::Synthetic,
                },
                flags,
            ))
        }
        "/pts" => {
            let mut entries = Vec::from([
                DirEntry {
                    ino: 6,
                    name: ".".into(),
                    kind: d_type::DT_DIR,
                },
                DirEntry {
                    ino: 1,
                    name: "..".into(),
                    kind: d_type::DT_DIR,
                },
            ]);
            for idx in ipc::pty::active_indices() {
                entries.push(DirEntry {
                    ino: 100 + u64::from(idx),
                    name: format!("{idx}"),
                    kind: d_type::DT_CHR,
                });
            }
            Ok(OpenFile::new(
                FileObject::Dir {
                    entries,
                    index: 0,
                    stat: synthetic_stat(6, 5, file_mode::S_IFDIR | 0o755, 0),
                    location: location.clone(),
                    backing: DirBacking::Synthetic,
                },
                flags,
            ))
        }
        "/watchdog" => update::open_watchdog(flags),
        "/hatos-bootenv" => update::open_bootenv(flags),
        "/null" => Ok(OpenFile::new(FileObject::Null, flags)),
        "/console" | "/ttyAMA0" => Ok(OpenFile::new(FileObject::Console, flags)),
        "/tty1" => Ok(OpenFile::new(FileObject::Tty1, flags)),
        "/fb0" => {
            if drivers::fb::info().is_some() {
                Ok(OpenFile::new(FileObject::Framebuffer { offset: 0 }, flags))
            } else {
                Err(-errno::ENOENT)
            }
        }
        "/audio" if drivers::audio::is_ready() => {
            drivers::audio::reset_stream();
            Ok(OpenFile::new(FileObject::Audio, flags))
        }
        "/audio-hdmi" if drivers::hdmi_audio::is_ready() => {
            Ok(OpenFile::new(FileObject::HdmiAudio, flags))
        }
        "/audio-usb" if drivers::usb_audio::is_ready() => {
            Ok(OpenFile::new(FileObject::UsbAudio, flags))
        }
        "/wifi" if drivers::cyw43::is_ready() => Ok(OpenFile::new(FileObject::Wifi, flags)),
        "/hci0" if drivers::bt_hci::is_ready() => Ok(OpenFile::new(FileObject::BtHci, flags)),
        "/sda" if drivers::usb_storage::is_ready() => {
            Ok(OpenFile::new(FileObject::UsbBlock { offset: 0 }, flags))
        }
        "/v3d" if drivers::v3d::is_ready() => Ok(OpenFile::new(FileObject::V3d, flags)),
        "/camera0" if drivers::camera::is_ready() => Ok(OpenFile::new(FileObject::Camera, flags)),
        "/gpiochip0" => Ok(OpenFile::new(FileObject::GpioChip, flags)),
        "/i2c-1" if drivers::i2c::is_ready() => {
            Ok(OpenFile::new(FileObject::I2c { addr: 0 }, flags))
        }
        "/spidev0.0" if drivers::spi::is_ready() => Ok(OpenFile::new(
            FileObject::Spi {
                mode: 0,
                speed_hz: 1_000_000,
                bits: 8,
            },
            flags,
        )),
        "/input" => {
            let mut entries = Vec::from([
                DirEntry {
                    ino: 9,
                    name: ".".into(),
                    kind: d_type::DT_DIR,
                },
                DirEntry {
                    ino: 1,
                    name: "..".into(),
                    kind: d_type::DT_DIR,
                },
            ]);
            if drivers::hid::is_enabled() {
                entries.push(DirEntry {
                    ino: evdev_ino(0),
                    name: "event0".into(),
                    kind: d_type::DT_CHR,
                });
                entries.push(DirEntry {
                    ino: evdev_ino(1),
                    name: "event1".into(),
                    kind: d_type::DT_CHR,
                });
                entries.push(DirEntry {
                    ino: evdev_ino(2),
                    name: "event2".into(),
                    kind: d_type::DT_CHR,
                });
            }
            Ok(OpenFile::new(
                FileObject::Dir {
                    entries,
                    index: 0,
                    stat: synthetic_stat(9, 5, file_mode::S_IFDIR | 0o755, 0),
                    location: location.clone(),
                    backing: DirBacking::Synthetic,
                },
                flags,
            ))
        }
        "/ptmx" => Ok(OpenFile::new(
            FileObject::PtyMaster(ipc::pty::alloc_pty()?),
            flags,
        )),
        other => {
            if let Some(index) = evdev_index(other) {
                return Ok(OpenFile::new(FileObject::Evdev { index }, flags));
            }
            if let Some(num_str) = other.strip_prefix("/pts/")
                && let Ok(idx) = num_str.parse::<u32>()
            {
                let pty = ipc::pty::open_slave(idx)?;
                return Ok(OpenFile::new(FileObject::PtySlave(pty), flags));
            }
            Err(-errno::ENOENT)
        }
    }
}

pub(super) fn stat(sub: &str) -> Result<Stat, i64> {
    match sub {
        _ if sd::node_minor(sub).is_some() => {
            sd::stat_device(sd::node_minor(sub).ok_or(-errno::ENOENT)?)
        }
        "/" | "/pts" | "/input" => Ok(synthetic_stat(1, 5, file_mode::S_IFDIR | 0o755, 0)),
        "/watchdog" => Ok(update::stat_watchdog()),
        "/hatos-bootenv" => update::stat_bootenv(),
        "/null" | "/console" | "/ttyAMA0" | "/tty1" | "/ptmx" => {
            Ok(synthetic_stat(2, 5, file_mode::S_IFCHR | 0o666, 0))
        }
        "/fb0" if drivers::fb::info().is_some() => {
            let mut st = synthetic_stat(8, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = 29 << 8;
            Ok(st)
        }
        "/audio" if drivers::audio::is_ready() => {
            let mut st = synthetic_stat(10, 5, file_mode::S_IFCHR | 0o666, 0);
            st.st_rdev = (14 << 8) | 4;
            Ok(st)
        }
        "/audio-hdmi" if drivers::hdmi_audio::is_ready() => {
            let mut st = synthetic_stat(16, 5, file_mode::S_IFCHR | 0o666, 0);
            st.st_rdev = (14 << 8) | 5;
            Ok(st)
        }
        "/wifi" if drivers::cyw43::is_ready() => {
            let mut st = synthetic_stat(11, 5, file_mode::S_IFCHR | 0o600, 0);
            st.st_rdev = (10 << 8) | 0xc8;
            Ok(st)
        }
        "/video0" if drivers::mmal::is_ready() => {
            let mut st = synthetic_stat(12, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = 81 << 8;
            Ok(st)
        }
        "/gpiochip0" => {
            let mut st = synthetic_stat(13, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = 254 << 8;
            Ok(st)
        }
        "/i2c-1" if drivers::i2c::is_ready() => {
            let mut st = synthetic_stat(14, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = (89 << 8) | 1;
            Ok(st)
        }
        "/spidev0.0" if drivers::spi::is_ready() => {
            let mut st = synthetic_stat(15, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = 153 << 8;
            Ok(st)
        }
        "/hci0" if drivers::bt_hci::is_ready() => {
            let mut st = synthetic_stat(17, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = (10 << 8) | 0xc9;
            Ok(st)
        }
        "/sda" if drivers::usb_storage::is_ready() => {
            let sz = usize::try_from(drivers::usb_storage::size_bytes()).unwrap_or(usize::MAX);
            let mut st = synthetic_stat(18, 5, file_mode::S_IFCHR | 0o660, sz);
            st.st_rdev = 8 << 8;
            Ok(st)
        }
        "/audio-usb" if drivers::usb_audio::is_ready() => {
            let mut st = synthetic_stat(19, 5, file_mode::S_IFCHR | 0o666, 0);
            st.st_rdev = (14 << 8) | 6;
            Ok(st)
        }
        "/v3d" if drivers::v3d::is_ready() => {
            let mut st = synthetic_stat(22, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = 226 << 8;
            Ok(st)
        }
        "/camera0" if drivers::camera::is_ready() => {
            let mut st = synthetic_stat(23, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = (81 << 8) | 1;
            Ok(st)
        }
        other => {
            if let Some(index) = evdev_index(other) {
                let mut st = synthetic_stat(evdev_ino(index), 5, file_mode::S_IFCHR | 0o660, 0);
                st.st_rdev = (13 << 8) | (0x40 + u64::from(index));
                return Ok(st);
            }
            if let Some(num_str) = other.strip_prefix("/pts/")
                && let Ok(idx) = num_str.parse::<u32>()
                && ipc::pty::exists(idx)
            {
                let mut st = synthetic_stat(100 + u64::from(idx), 5, file_mode::S_IFCHR | 0o620, 0);
                st.st_rdev = (136 << 8) | u64::from(idx & 0xff);
                return Ok(st);
            }
            Err(-errno::ENOENT)
        }
    }
}

fn evdev_index(sub: &str) -> Option<u8> {
    if !drivers::hid::is_enabled() {
        return None;
    }
    match sub {
        "/input/event0" => Some(0),
        "/input/event1" => Some(1),
        "/input/event2" => Some(2),
        _ => None,
    }
}

pub(super) fn evdev_ino(index: u8) -> u64 {
    match index {
        0 => 20,
        1 => 21,
        _ => 22 + u64::from(index),
    }
}

pub(super) fn pts_path(path: &str) -> alloc::string::String {
    if path == "/" {
        "/pts".into()
    } else {
        format!("/pts{path}")
    }
}
