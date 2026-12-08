#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = kernel_core::elf::parse(data);
    for entry in kernel_core::cpio::iter(data) {
        if entry.is_err() {
            break;
        }
    }
});
