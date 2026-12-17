//! Test-only kernel command-line options for the observability smoke tests.
//!
//! `hatos.test=panic` makes the kernel panic on purpose once drivers and
//! secondary CPUs are up, so `scripts/smoke-rust-panic.py` can check the
//! panic record. The option is short because the A/B boot selector limits
//! the whole kernel command line to 192 bytes.

/// The command-line token that requests a forced panic.
pub const TEST_PANIC: &str = "hatos.test=panic";

/// Whether `cmdline` holds the exact whitespace-separated token [`TEST_PANIC`].
#[must_use]
pub fn panic_requested(cmdline: &str) -> bool {
    cmdline.split_whitespace().any(|arg| arg == TEST_PANIC)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_token_only() {
        assert!(panic_requested("console=ttyAMA0 hatos.test=panic"));
        assert!(panic_requested("hatos.test=panic"));
        assert!(panic_requested("a\thatos.test=panic\nb"));
        assert!(!panic_requested(""));
        assert!(!panic_requested("hatos.test=panicky"));
        assert!(!panic_requested("xhatos.test=panic"));
        assert!(!panic_requested("hatos.test=oom"));
    }
}
