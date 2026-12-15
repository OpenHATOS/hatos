#![no_main]

use libfuzzer_sys::fuzz_target;

// Every line of arbitrary serial output goes through the gap-line parser. A line that
// parses must satisfy the grammar's bounds, so the fuzzer also checks those invariants.
fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    for line in text.split('\n') {
        if let Ok(Some(gap)) = hatos_gap_line::parse_line(line) {
            assert!(!gap.name.is_empty() && gap.name.len() <= hatos_gap_line::NAME_MAX);
            assert!(!gap.comm.is_empty() && gap.comm.len() <= hatos_gap_line::COMM_MAX);
            assert!(!gap.result.is_empty());
            assert!(gap.count.is_none_or(|count| count >= 1));
        }
    }
});
