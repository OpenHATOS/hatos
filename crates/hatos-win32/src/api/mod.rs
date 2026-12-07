pub mod advapi32;
pub mod crt;
pub mod kernel32;
pub mod ntdll;
pub mod ws2_32;

/// Normalize a DLL name (lowercase, stripping path prefixes) and resolve `api-ms-win-*` API sets.
#[must_use]
pub fn canonical_dll_name(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw)
        .to_ascii_lowercase();
    if base.starts_with("api-ms-win-crt-") {
        return "ucrtbase.dll".to_string();
    }
    if base.starts_with("api-ms-win-core-") || base == "kernelbase.dll" {
        return "kernel32.dll".to_string();
    }
    if base.starts_with("api-ms-win-security-") {
        return "advapi32.dll".to_string();
    }
    base
}

/// Resolve a builtin export across `ntdll`, `kernel32`, `advapi32`, `ws2_32`, and `crt`.
#[must_use]
pub fn resolve_builtin(dll_name: &str, symbol_name: &str) -> Option<u64> {
    let canon = canonical_dll_name(dll_name);
    match canon.as_str() {
        "ntdll.dll" => ntdll::resolve(symbol_name),
        "kernel32.dll" => kernel32::resolve(symbol_name).or_else(|| ntdll::resolve(symbol_name)),
        "advapi32.dll" => advapi32::resolve(symbol_name),
        "ws2_32.dll" => ws2_32::resolve(symbol_name),
        "msvcrt.dll" | "ucrtbase.dll" => crt::resolve(symbol_name),
        _ => None,
    }
}

/// Return the list of builtin DLL names and their exported symbols for synthetic PE registration.
#[must_use]
pub fn builtin_dll_specs() -> Vec<(&'static str, &'static [&'static str], u64)> {
    vec![
        ("ntdll.dll", ntdll::EXPORTS, 0x0000_7FF8_0000_0000),
        ("kernel32.dll", kernel32::EXPORTS, 0x0000_7FF8_0100_0000),
        ("advapi32.dll", advapi32::EXPORTS, 0x0000_7FF8_0200_0000),
        ("ws2_32.dll", ws2_32::EXPORTS, 0x0000_7FF8_0300_0000),
        ("ucrtbase.dll", crt::EXPORTS, 0x0000_7FF8_0400_0000),
        ("msvcrt.dll", crt::EXPORTS, 0x0000_7FF8_0500_0000),
    ]
}
