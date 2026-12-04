//! Bounded collection from a hardware entropy source.

/// Collect bytes with a request-wide poll budget; partial output must not be used on failure.
pub fn fill_with(mut next: impl FnMut() -> Option<u32>, dest: &mut [u8], budget: usize) -> bool {
    let mut remaining = budget;
    for chunk in dest.chunks_mut(4) {
        let word = loop {
            if remaining == 0 {
                return false;
            }
            remaining -= 1;
            if let Some(word) = next() {
                break word;
            }
            core::hint::spin_loop();
        };
        chunk.copy_from_slice(&word.to_ne_bytes()[..chunk.len()]);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn budget_applies_to_entire_request() {
        let mut out = [0; 8];
        let mut calls = 0;
        assert!(!fill_with(
            || {
                calls += 1;
                (calls == 1).then_some(42)
            },
            &mut out,
            3
        ));
        assert_eq!(calls, 3);
        assert!(fill_with(|| Some(7), &mut out, 2));
        assert!(fill_with(|| None, &mut [], 0));
    }
}
