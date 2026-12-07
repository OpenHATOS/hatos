//! Hardware-independent, host-testable core building blocks for the HATOS Rust kernel.
#![cfg_attr(not(test), no_std)]

pub mod abi;
pub mod block;
pub mod bt_hci;
pub mod cpio;
pub mod cred;
pub mod dtb;
pub mod elf;
pub mod entropy;
pub mod ext2;
pub mod ext4;
pub mod fat32;
pub mod frame;
pub mod hid;
pub mod jbd2;
pub mod jobctl;
pub mod limits;
pub mod lock;
pub mod mount;
pub mod oom;
pub mod periph;
pub mod pmap;
pub mod procfs;
pub mod resource;
pub mod retry;
pub mod ring;
pub mod select;
pub mod sigframe;
pub mod sigqueue;
pub mod swap;
pub mod thermal;
pub mod timer;
pub mod usb_class;
pub mod v3d;
pub mod vchiq_mmal;
pub mod vfs;
