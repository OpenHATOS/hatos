#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = hatos_fsprobe::crc32c(0, data);
    if let Ok(sb) = <&[u8; 1024]>::try_from(data.get(..1024).unwrap_or(&[])) {
        let _ = hatos_fsprobe::Ext4Super::parse(sb);
    }
    if let Ok(page) = <&[u8; 4096]>::try_from(data.get(..4096).unwrap_or(&[])) {
        let _ = hatos_fsprobe::SwapHeader::parse(page);
    }
});
