//! AArch64 fixture for the read-only ext4 smoke on a disposable SD image.

use std::{
    env,
    ffi::{CString, c_char, c_int, c_ulong, c_void},
    fs,
    io::Read,
    os::fd::{AsRawFd, FromRawFd},
    os::unix::fs::FileExt,
    process::Command,
};

const SOURCE: &str = "/dev/mmcblk0p2";
const ROOT: &str = "/tmp/ext4";
const SECOND: &str = "/tmp/ext4-second";
const RDONLY: c_ulong = 1;
const DETACH: c_int = 2;
const O_PATH: c_int = 0o10000000;
const SYS_OPENAT: std::ffi::c_long = 56;
const SYS_GETDENTS64: std::ffi::c_long = 61;

unsafe extern "C" {
    fn mount(
        src: *const c_char,
        dst: *const c_char,
        fs: *const c_char,
        flags: c_ulong,
        data: *const c_void,
    ) -> c_int;
    fn umount2(target: *const c_char, flags: c_int) -> c_int;
    fn setresuid(real: u32, effective: u32, saved: u32) -> c_int;
    fn syscall(number: std::ffi::c_long, ...) -> std::ffi::c_long;
}

fn check(result: c_int) -> std::io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn mount_from(source: &str, target: &str, filesystem: &str, flags: c_ulong) -> std::io::Result<()> {
    let (src, dst, kind) = (
        CString::new(source).unwrap(),
        CString::new(target).unwrap(),
        CString::new(filesystem).unwrap(),
    );
    // SAFETY: The source, target and filesystem names are live C strings.
    check(unsafe {
        mount(
            src.as_ptr(),
            dst.as_ptr(),
            kind.as_ptr(),
            flags,
            std::ptr::null(),
        )
    })
}

fn mount_at(target: &str, flags: c_ulong) -> std::io::Result<()> {
    mount_from(SOURCE, target, "ext4", flags)
}

fn unmount(target: &str, flags: c_int) -> std::io::Result<()> {
    let dst = CString::new(target).unwrap();
    // SAFETY: The target is a live C string for the duration of the call.
    check(unsafe { umount2(dst.as_ptr(), flags) })
}

fn main() {
    if !fs::read_to_string("/proc/version").is_ok_and(|version| version.contains("HATOS-kernel"))
        || !fs::read_to_string("/proc/cmdline").is_ok_and(|line| {
            line.split_ascii_whitespace()
                .any(|arg| arg == "hatos.disposable_vm=1")
        })
    {
        eprintln!("this check requires the disposable HATOS QEMU guest");
        std::process::exit(2);
    }
    if env::args().nth(1).as_deref() == Some("--unprivileged") {
        // SAFETY: The child permanently drops all three UIDs.
        check(unsafe { setresuid(1000, 1000, 1000) }).unwrap();
        for private in ["private/visible-file", "secret"] {
            assert_eq!(
                fs::File::open(format!("{ROOT}/{private}"))
                    .unwrap_err()
                    .raw_os_error(),
                Some(13)
            );
        }
        assert_eq!(
            fs::read_to_string(format!("{ROOT}/etc/marker")).unwrap(),
            "rust-ext4\n"
        );
        let path_fd = |name| {
            let path = CString::new(format!("{ROOT}/{name}")).unwrap();
            // SAFETY: The pathname is a live C string. On success the
            // syscall returns a new descriptor that this File owns.
            unsafe {
                let fd = syscall(SYS_OPENAT, -100i32, path.as_ptr(), O_PATH, 0u32);
                assert!(fd >= 0, "{}", std::io::Error::last_os_error());
                fs::File::from_raw_fd(c_int::try_from(fd).unwrap())
            }
        };
        let mut secret = path_fd("secret");
        assert!(secret.metadata().unwrap().is_file());
        let mut buffer = [0u8; 64];
        assert_eq!(
            secret.read(&mut buffer).unwrap_err().raw_os_error(),
            Some(9)
        );
        assert_eq!(
            secret.read_at(&mut buffer, 0).unwrap_err().raw_os_error(),
            Some(9)
        );
        let dir = path_fd("private");
        // SAFETY: The output buffer is valid for the provided byte count.
        let result = unsafe {
            syscall(
                SYS_GETDENTS64,
                dir.as_raw_fd(),
                buffer.as_mut_ptr(),
                buffer.len(),
            )
        };
        assert_eq!(result, -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(9));
        return;
    }

    fs::create_dir(ROOT).unwrap();
    fs::create_dir(SECOND).unwrap();
    assert_eq!(mount_at(ROOT, 0).unwrap_err().raw_os_error(), Some(30));
    mount_at(ROOT, RDONLY).unwrap();
    assert_eq!(
        mount_at(SECOND, RDONLY).unwrap_err().raw_os_error(),
        Some(16)
    );
    fs::write("/tmp/file-bind", []).unwrap();
    assert_eq!(
        mount_from(&format!("{ROOT}/etc/marker"), "/tmp/file-bind", "", 4096)
            .unwrap_err()
            .raw_os_error(),
        Some(95),
    );
    mount_from(&format!("{ROOT}/etc"), SECOND, "", 4096).unwrap();
    assert_eq!(
        fs::read_to_string(format!("{SECOND}/marker")).unwrap(),
        "rust-ext4\n"
    );
    unmount(SECOND, 0).unwrap();
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap();
    assert!(
        mountinfo
            .lines()
            .any(|line| line.contains("179:2 / /tmp/ext4 ro - ext4 "))
    );
    assert_eq!(
        fs::read_to_string(format!("{ROOT}/etc/marker")).unwrap(),
        "rust-ext4\n"
    );
    let found = Command::new(format!("{ROOT}/bin/coreutils"))
        .args(["echo", "exec from ext4"])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert_eq!(found.stdout, b"exec from ext4\n");
    assert!(
        Command::new("/bin/ext4-check")
            .arg("--unprivileged")
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        fs::write(format!("{ROOT}/refused"), b"no")
            .unwrap_err()
            .raw_os_error(),
        Some(30)
    );

    let mut file = fs::File::open(format!("{ROOT}/payload")).unwrap();
    unmount(ROOT, DETACH).unwrap();
    assert_eq!(
        mount_at(SECOND, RDONLY).unwrap_err().raw_os_error(),
        Some(16)
    );
    let mut data = Vec::new();
    file.read_to_end(&mut data).unwrap();
    assert_eq!(data.len(), 3 * 1024 * 1024);
    assert!(
        data.iter()
            .enumerate()
            .all(|(i, &byte)| usize::from(byte) == i % 251)
    );
    drop(file);
    mount_at(SECOND, RDONLY).unwrap();
    unmount(SECOND, 0).unwrap();
    println!("EXT4 READ AND EXEC PASS");
}
