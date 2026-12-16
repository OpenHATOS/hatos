//! The opt-in NFS test uses a dedicated network directory.
//! Default fixtures live under `build/fixtures/hatos-image-tests/`.
//! No test here uses a real block device.

mod ab1;
mod basic;
mod cli;
mod debugfs_script;
mod fsck;
mod install;
#[cfg(target_os = "linux")]
mod nfs;
mod support;
