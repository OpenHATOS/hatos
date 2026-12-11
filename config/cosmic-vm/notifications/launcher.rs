//! Launch the HATOS adaptation of System76 COSMIC Notifications Epoch 1.0.15.
//!
//! COSMIC Session starts this entry point with the panel socket on an
//! inherited descriptor. Replacing the process keeps the descriptor open.
use std::{os::unix::process::CommandExt, process::Command};

fn main() {
    let error = Command::new("/usr/bin/hatos-cosmic-notifications")
        .args(std::env::args_os().skip(1))
        .exec();
    eprintln!("HATOS notification daemon: {error}");
    std::process::exit(1);
}
