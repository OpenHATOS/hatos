#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(pe) = hatos_pe::PeImage::parse(data) else {
        return;
    };
    let _ = pe.relocations();
    let _ = pe.imports();
    let _ = pe.delay_imports();
    let _ = pe.exports();
    let _ = pe.tls_directory();
    if let Ok(funcs) = pe.runtime_functions() {
        for func in funcs.iter().take(16) {
            let _ = hatos_pe::parse_unwind_info(&pe, func.unwind_info_address);
        }
    }
});
