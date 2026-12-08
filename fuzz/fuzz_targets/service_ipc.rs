#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = serde_json::from_slice::<hatos_service::Request>(data);
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = toml::from_str::<hatos_service::Unit>(text);
    }
});
