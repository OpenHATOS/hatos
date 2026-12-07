//! `hatos-bootcode`: host tooling for the HATOS open Raspberry Pi 3 B boot
//! firmware. See the library crate for the register map and image layout.

use std::io::Write as _;
use std::process::ExitCode;

use hatos_bootcode::{image, regs};

const USAGE: &str = "\
hatos-bootcode — host tooling for the HATOS open Pi 3 B boot firmware

Usage:
  hatos-bootcode regs [--c-header]   Print the VideoCore IV register map
  hatos-bootcode entry <file>        Print the boot image entry address
  hatos-bootcode info <file>         Print a boot image layout summary
  hatos-bootcode --help              Show this help
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("regs") => cmd_regs(&args[1..]),
        Some("entry") => cmd_entry(&args[1..]),
        Some("info") => cmd_info(&args[1..]),
        Some("--help" | "-h" | "help") | None => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("unknown command: {other}\n\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_regs(rest: &[String]) -> ExitCode {
    if rest.first().map(String::as_str) == Some("--c-header") {
        match regs::write_c_header(&mut std::io::stdout()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        }
    } else {
        print!("{}", regs::render_table());
        ExitCode::SUCCESS
    }
}

fn cmd_entry(rest: &[String]) -> ExitCode {
    let Some(path) = rest.first() else {
        eprintln!("usage: hatos-bootcode entry <file>");
        return ExitCode::FAILURE;
    };
    match std::fs::read(path) {
        Ok(bytes) => {
            println!("0x{:08x}", image::entry(&bytes));
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {path}: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_info(rest: &[String]) -> ExitCode {
    let Some(path) = rest.first() else {
        eprintln!("usage: hatos-bootcode info <file>");
        return ExitCode::FAILURE;
    };
    match std::fs::read(path) {
        Ok(bytes) => {
            let layout = image::Layout::of(&bytes);
            let _ = writeln!(std::io::stdout(), "file          {path}");
            let _ = writeln!(
                std::io::stdout(),
                "size          {} bytes (0x{:x})",
                layout.size,
                layout.size
            );
            let _ = writeln!(
                std::io::stdout(),
                "kind          {}",
                if layout.is_elf { "ELF" } else { "raw image" }
            );
            let _ = writeln!(
                std::io::stdout(),
                "load base     0x{:08x}",
                layout.load_base
            );
            let _ = writeln!(std::io::stdout(), "entry         0x{:08x}", layout.entry);
            let _ = writeln!(
                std::io::stdout(),
                "leading zeros {} bytes",
                layout.leading_zeros
            );
            let _ = writeln!(
                std::io::stdout(),
                "fits 128 KiB  {}",
                if layout.fits_sram() { "yes" } else { "no" }
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {path}: {err}");
            ExitCode::FAILURE
        }
    }
}
