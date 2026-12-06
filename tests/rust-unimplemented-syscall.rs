//! AArch64 guest fixture verifying repeated unimplemented syscalls return ENOSYS cleanly.

use std::{ffi::c_long, io};

const UNIMPLEMENTED_SYSCALL_NR: c_long = 9999;
const ENOSYS: i32 = 38;
const CALL_COUNT: usize = 1000;

unsafe extern "C" {
    fn syscall(n: c_long, ...) -> c_long;
}

fn main() {
    let zero: c_long = 0;
    println!("ENOSYS BURST BEGIN");
    for iteration in 0..CALL_COUNT {
        // SAFETY: Syscall 9999 is unimplemented; musl's variadic syscall() reads six argument slots.
        let ret = unsafe { syscall(UNIMPLEMENTED_SYSCALL_NR, zero, zero, zero, zero, zero, zero) };
        assert_eq!(ret, -1, "iteration {iteration} returned {ret}, expected -1");
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(ENOSYS),
            "iteration {iteration} returned unexpected errno"
        );
    }
    println!("ENOSYS BURST PASS count={CALL_COUNT} nr={UNIMPLEMENTED_SYSCALL_NR}");
}
