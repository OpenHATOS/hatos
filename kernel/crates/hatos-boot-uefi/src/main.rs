//! Boot the confirmed GPT bank, or consume a trial durably before launching it.
#![cfg_attr(target_os = "uefi", no_main)]
#![cfg_attr(target_os = "uefi", no_std)]

#[cfg(not(target_os = "uefi"))]
compile_error!("build hatos-boot-uefi for x86_64-unknown-uefi");

#[cfg(target_os = "uefi")]
#[path = "../../hatos-boot/src/env.rs"]
#[allow(dead_code)]
mod env;

#[cfg(target_os = "uefi")]
mod selector;
