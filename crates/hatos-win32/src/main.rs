#![forbid(unsafe_code)]
#![allow(clippy::cast_possible_wrap)]
//! `hatos-win` CLI runner for executing x86-64 Windows PE executables on HATOS/Linux.

use std::path::PathBuf;
use std::process;

use hatos_win32::{
    LinuxPlatform, ProcessEnvBlock, execute_loaded_exe, init_runtime, install_signal_handlers,
    load_pe_path, register_builtin_modules,
};
use hatos_winsrv::WinSrvClient;

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let mut server_sock: Option<PathBuf> = None;
    let mut force_relocate = false;
    let mut exe_idx = None;

    let mut i = 0;
    while i < raw_args.len() {
        match raw_args[i].as_str() {
            "--server" => {
                if i + 1 >= raw_args.len() {
                    eprintln!("hatos-win: --server requires a socket path");
                    process::exit(2);
                }
                server_sock = Some(PathBuf::from(&raw_args[i + 1]));
                i += 2;
            }
            "--relocate" => {
                force_relocate = true;
                i += 1;
            }
            "--help" | "-h" => {
                println!("Usage: hatos-win [--server <sock>] [--relocate] <exe> [args...]");
                return;
            }
            _ => {
                exe_idx = Some(i);
                break;
            }
        }
    }

    let Some(idx) = exe_idx else {
        eprintln!("Usage: hatos-win [--server <sock>] [--relocate] <exe> [args...]");
        process::exit(2);
    };

    let exe_path = PathBuf::from(&raw_args[idx]);
    let guest_args: Vec<String> = raw_args[idx..].to_vec();
    let cmdline = guest_args
        .iter()
        .map(|a| {
            if a.contains(' ') {
                format!("\"{a}\"")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");

    let winsrv = match server_sock {
        Some(ref p) => match WinSrvClient::connect(p) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("hatos-win: failed to connect to {}: {e}", p.display());
                process::exit(1);
            }
        },
        None => WinSrvClient::in_process(),
    };

    let env_vars: Vec<(String, String)> = std::env::vars().collect();
    init_runtime(winsrv, cmdline.clone(), env_vars.clone(), &guest_args);

    let plat = LinuxPlatform;
    let pid = u64::from(process::id());
    let img_display = exe_path.to_string_lossy().into_owned();
    let mut env = match ProcessEnvBlock::allocate(&plat, pid, 1, &img_display, &cmdline, &env_vars)
    {
        Ok(e) => e,
        Err(e) => {
            eprintln!("hatos-win: TEB/PEB setup failed: {e}");
            process::exit(1);
        }
    };

    if let Err(e) = register_builtin_modules(&plat, &mut env) {
        eprintln!("hatos-win: builtin DLL registration failed: {e}");
        process::exit(1);
    }

    install_signal_handlers();

    let mut search_dirs = Vec::new();
    if let Some(parent) = exe_path.parent()
        && !parent.as_os_str().is_empty()
    {
        search_dirs.push(parent.to_path_buf());
    }
    search_dirs.push(PathBuf::from("."));

    let exe = match load_pe_path(&plat, &mut env, &exe_path, &search_dirs, force_relocate) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("hatos-win: failed to load {}: {e}", exe_path.display());
            process::exit(1);
        }
    };

    match execute_loaded_exe(&plat, &env, &exe) {
        Ok(code) => process::exit(code as i32),
        Err(e) => {
            eprintln!("hatos-win: execution error: {e}");
            process::exit(1);
        }
    }
}
