use std::{env, path::PathBuf};

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let linker_script = manifest_dir.join("linker.ld");
    println!("cargo:rerun-if-changed={}", linker_script.display());
    println!("cargo:rustc-check-cfg=cfg(has_initramfs)");

    let target = env::var("TARGET").unwrap_or_default();
    if target.starts_with("aarch64-unknown-none") {
        println!("cargo:rustc-link-arg=-T{}", linker_script.display());
    }

    if let Ok(initramfs) = env::var("HATOS_INITRAMFS_CPIO")
        && !initramfs.is_empty()
    {
        println!("cargo:rerun-if-changed={initramfs}");
        println!("cargo:rustc-env=HATOS_INITRAMFS_CPIO={initramfs}");
        println!("cargo:rustc-cfg=has_initramfs");
    }
    println!("cargo:rerun-if-env-changed=HATOS_INITRAMFS_CPIO");
    let extra_cmdline = env::var("HATOS_EXTRA_CMDLINE").unwrap_or_default();
    println!("cargo:rustc-env=HATOS_EXTRA_CMDLINE={extra_cmdline}");
    println!("cargo:rerun-if-env-changed=HATOS_EXTRA_CMDLINE");
}
