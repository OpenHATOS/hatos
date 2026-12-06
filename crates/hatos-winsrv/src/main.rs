#![forbid(unsafe_code)]
//! `hatos-winsrv` daemon binary for HATOS Windows compatibility layer.

use std::path::PathBuf;
use std::process;

use hatos_winsrv::{ServerState, serve_unix};

fn main() {
    let mut args = std::env::args().skip(1);
    let mut socket_path = PathBuf::from("/tmp/hatos-winsrv.sock");
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" | "-s" => {
                if let Some(val) = args.next() {
                    socket_path = PathBuf::from(val);
                } else {
                    eprintln!("hatos-winsrv: --socket requires a path");
                    process::exit(2);
                }
            }
            "--help" | "-h" => {
                println!("Usage: hatos-winsrv [--socket <path>]");
                return;
            }
            other => {
                eprintln!("hatos-winsrv: unknown argument {other}");
                process::exit(2);
            }
        }
    }

    let state = ServerState::new();
    if let Err(err) = serve_unix(&socket_path, &state) {
        eprintln!("hatos-winsrv failed on {}: {err}", socket_path.display());
        process::exit(1);
    }
}
