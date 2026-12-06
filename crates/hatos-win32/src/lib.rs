#![deny(unsafe_code)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_ptr_alignment,
    clippy::missing_panics_doc,
    clippy::similar_names,
    clippy::too_many_lines,
    clippy::single_match_else,
    clippy::match_same_arms,
    clippy::not_unsafe_ptr_arg_deref
)]
#![doc = "Userspace Win32/NT compatibility runtime, PE loader, and SEH dispatcher for HATOS."]

pub mod api;
pub mod loader;
pub mod platform;
pub mod runtime;
pub mod seh;
pub mod teb;
pub mod trampoline;

#[cfg(test)]
mod tests_extra;

pub use loader::{
    LoadError, execute_loaded_exe, load_pe_bytes, load_pe_path, register_builtin_modules,
};
pub use platform::{LinuxPlatform, MockPlatform, Platform, ProtFlags};
pub use runtime::{init_runtime, rt};
pub use seh::install_signal_handlers;
pub use teb::ProcessEnvBlock;

#[cfg(test)]
mod tests {
    use super::*;
    use hatos_pe::build_stub_pe;
    use hatos_winsrv::WinSrvClient;

    #[test]
    fn mock_platform_registers_builtins_and_teb_peb() {
        let plat = MockPlatform::new();
        let _ = init_runtime(
            WinSrvClient::in_process(),
            "\"app.exe\" --flag".to_string(),
            vec![("OS".to_string(), "Windows_NT".to_string())],
            &["app.exe".to_string(), "--flag".to_string()],
        );
        let mut env = ProcessEnvBlock::allocate(
            &plat,
            1234,
            1,
            "Z:\\app.exe",
            "\"app.exe\" --flag",
            &[("OS".to_string(), "Windows_NT".to_string())],
        )
        .expect("TEB/PEB allocation succeeds");

        register_builtin_modules(&plat, &mut env).expect("builtin registration succeeds");

        let mods = rt().modules.lock().expect("modules lock");
        assert!(mods.iter().any(|m| m.name == "kernel32.dll"));
        assert!(mods.iter().any(|m| m.name == "ntdll.dll"));
        assert!(mods.iter().any(|m| m.name == "advapi32.dll"));
        assert!(mods.iter().any(|m| m.name == "ws2_32.dll"));
    }

    #[test]
    fn mprotect_failure_is_propagated() {
        let plat = MockPlatform::new();
        *plat.fail_mprotect.lock().unwrap() = true;
        let _ = init_runtime(
            WinSrvClient::in_process(),
            "app.exe".to_string(),
            vec![],
            &["app.exe".to_string()],
        );
        let env_err = ProcessEnvBlock::allocate(&plat, 1, 1, "app.exe", "app.exe", &[])
            .expect_err("mprotect failure must be returned");
        assert_eq!(env_err.kind(), std::io::ErrorKind::PermissionDenied);

        *plat.fail_mprotect.lock().unwrap() = false;
        let mut env_ok = ProcessEnvBlock::allocate(&plat, 1, 1, "app.exe", "app.exe", &[]).unwrap();
        let stub = build_stub_pe("custom.dll", 0x1_8000_0000, &["ExportA"]);
        *plat.fail_mprotect.lock().unwrap() = true;
        let err = load_pe_bytes(&plat, &mut env_ok, "custom.dll", &stub, &[], true).unwrap_err();
        assert!(matches!(err, LoadError::Io(_)));
    }

    #[test]
    fn api_set_redirection_paths_and_builtins() {
        assert_eq!(
            api::canonical_dll_name("C:\\Windows\\System32\\KERNELBASE.DLL"),
            "kernel32.dll"
        );
        assert_eq!(
            api::canonical_dll_name("api-ms-win-crt-runtime-l1-1-0.dll"),
            "ucrtbase.dll"
        );
        assert_eq!(
            api::canonical_dll_name("api-ms-win-core-synch-l1-2-0.dll"),
            "kernel32.dll"
        );
        assert_eq!(
            runtime::win_path_to_host("Z:\\tmp\\work\\probe.txt"),
            "/tmp/work/probe.txt"
        );
        assert!(api::resolve_builtin("ntdll.dll", "RtlUnwind").is_some());
        assert!(api::resolve_builtin("kernel32.dll", "ExitProcess").is_some());
        assert!(api::resolve_builtin("advapi32.dll", "RegOpenKeyExW").is_some());
        assert!(api::resolve_builtin("ws2_32.dll", "WSAStartup").is_some());
        assert!(api::resolve_builtin("ucrtbase.dll", "malloc").is_some());
        assert!(api::resolve_builtin("unknown.dll", "Nope").is_none());
    }
}
