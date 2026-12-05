//! AArch64 fixture run by the drive-less mount namespace QEMU smoke.

use std::{
    env,
    ffi::{CString, c_char, c_int, c_long, c_ulong, c_void},
    fs,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{fs::MetadataExt, process::CommandExt},
    },
};
unsafe extern "C" {
    fn syscall(n: c_long, ...) -> c_long;
    fn setresuid(real: u32, effective: u32, saved: u32) -> c_int;
    fn mount(
        src: *const c_char,
        dst: *const c_char,
        fs: *const c_char,
        flags: c_ulong,
        data: *const c_void,
    ) -> c_int;
    fn umount2(target: *const c_char, flags: c_int) -> c_int;
    fn openat(dirfd: c_int, name: *const c_char, flags: c_int) -> c_int;
}
fn call(ret: i64) -> std::io::Result<()> {
    if ret == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}
fn cs(s: &str) -> CString {
    CString::new(s).unwrap()
}
fn mnt(src: &str, dst: &str, fs: &str, flags: c_ulong, data: &str) -> std::io::Result<()> {
    let (src, dst, fs, data) = (cs(src), cs(dst), cs(fs), cs(data));
    // SAFETY: All pointers refer to live NUL-terminated strings.
    call(i64::from(unsafe {
        mount(
            src.as_ptr(),
            dst.as_ptr(),
            fs.as_ptr(),
            flags,
            data.as_ptr().cast(),
        )
    }))
}
fn unmount(dst: &str, flags: i32) -> std::io::Result<()> {
    // SAFETY: The temporary C string lives through the call.
    call(i64::from(unsafe { umount2(cs(dst).as_ptr(), flags) }))
}
fn errno(error: std::io::Result<()>, n: i32) {
    assert_eq!(error.unwrap_err().raw_os_error(), Some(n));
}
fn main() {
    if env::args().nth(1).as_deref() == Some("--after-pivot") {
        assert_eq!(fs::read_to_string("/boot.marker").unwrap(), "new root");
        println!("PIVOT ROOT PASS");
        return;
    }
    let disposable = env::args().nth(1).as_deref() == Some("--disposable-vm")
        && fs::read_to_string("/proc/cmdline").is_ok_and(|cmdline| {
            cmdline
                .split_ascii_whitespace()
                .any(|arg| arg == "hatos.disposable_vm=1")
        })
        && fs::read_to_string("/proc/version")
            .is_ok_and(|version| version.contains("HATOS-kernel"))
        && fs::metadata("/etc/hatos/units").is_ok_and(|units| units.is_dir());
    if !disposable {
        eprintln!("mount namespace fixture requires a disposable HATOS guest");
        std::process::exit(2);
    }

    if env::args().nth(2).as_deref() == Some("--unprivileged-check") {
        // SAFETY: The disposable child permanently drops all three UIDs.
        call(i64::from(unsafe { setresuid(1000, 1000, 1000) })).unwrap();
        errno(mnt("none", "/missing", "tmpfs", 0, ""), 1);
        errno(unmount("/missing", 0), 1);
        let missing = cs("/missing");
        // SAFETY: Both arguments to AArch64 pivot_root are live C strings.
        errno(
            call(unsafe { syscall(41, missing.as_ptr(), missing.as_ptr()) }),
            1,
        );
        return;
    }
    let user_check = std::process::Command::new("/bin/mount-check")
        .args(["--disposable-vm", "--unprivileged-check"])
        .status()
        .unwrap();
    assert!(user_check.success());
    let (bind, move_mount, remount, detach) = (4096, 8192, 32, 2);
    for path in [
        "/tmp/fs-a",
        "/tmp/fs-b",
        "/tmp/fs-c",
        "/tmp/recursive",
        "/tmp/pivot",
    ] {
        fs::create_dir(path).unwrap();
    }
    mnt("tmpfs", "/tmp/fs-a", "tmpfs", 0, "mode=700,size=8m").unwrap();
    assert_eq!(fs::metadata("/tmp/fs-a").unwrap().mode() & 0o777, 0o700);
    fs::write("/tmp/fs-a/file", "hello").unwrap();
    fs::create_dir("/tmp/fs-a/inner").unwrap();
    mnt("tmpfs", "/tmp/fs-a/inner", "tmpfs", 0, "").unwrap();
    fs::write("/tmp/fs-a/inner/marker", "recursive").unwrap();
    mnt("/tmp/fs-a", "/tmp/recursive", "", bind | 16384, "").unwrap();
    assert_eq!(
        fs::read_to_string("/tmp/recursive/inner/marker").unwrap(),
        "recursive"
    );
    assert_eq!(
        unmount("/tmp/recursive", 0).unwrap_err().raw_os_error(),
        Some(16)
    );
    unmount("/tmp/recursive", detach).unwrap();
    unmount("/tmp/fs-a/inner", 0).unwrap();
    env::set_current_dir("/tmp/fs-a").unwrap();
    errno(unmount("/tmp/fs-a", 0), 16);
    env::set_current_dir("/").unwrap();
    let mut opened = fs::OpenOptions::new()
        .write(true)
        .open("/tmp/fs-a/file")
        .unwrap();
    errno(unmount("/tmp/fs-a", 0), 16);
    mnt("/tmp/fs-a", "/tmp/fs-b", "", bind, "").unwrap();
    mnt("", "/tmp/fs-b", "", bind | remount | 1, "").unwrap();
    errno(fs::write("/tmp/fs-b/new", "won't write"), 30);
    opened.write_all(b"world").unwrap();
    fs::copy("/bin/hatosctl", "/tmp/fs-a/noexec-check").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions("/tmp/fs-a/noexec-check", fs::Permissions::from_mode(0o755)).unwrap();
    mnt("", "/tmp/fs-a", "", remount | 1 | 8, "").unwrap();
    let refused = std::process::Command::new("/tmp/fs-a/noexec-check").spawn();
    assert_eq!(refused.unwrap_err().raw_os_error(), Some(13));
    errno(opened.write_all(b"readonly"), 30);
    mnt("/tmp/fs-a", "/tmp/fs-c", "", move_mount, "").unwrap();
    assert_eq!(fs::read_to_string("/tmp/fs-c/file").unwrap(), "world");
    assert!(fs::read_to_string("/tmp/fs-a/file").is_err());
    let directory = fs::File::open("/tmp/fs-c").unwrap();
    unmount("/tmp/fs-c", detach).unwrap();
    assert!(fs::read_to_string("/tmp/fs-c/file").is_err());
    // SAFETY: The directory descriptor and temporary C string are live.
    let fd = unsafe { openat(directory.as_raw_fd(), cs("file").as_ptr(), 0) };
    assert!(
        fd >= 0,
        "openat after detach: {}",
        std::io::Error::last_os_error()
    );
    let mut text = String::new();
    // SAFETY: The successful openat returned a fresh owned descriptor.
    unsafe { fs::File::from_raw_fd(fd) }
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "world");
    let table = fs::read_to_string("/proc/self/mountinfo").unwrap();
    assert!(table.lines().any(|line| line.contains(" /tmp/fs-b ro ")));
    assert!(!table.lines().any(|line| line.contains(" /tmp/fs-c ")));
    drop(opened);
    drop(directory);
    unmount("/tmp/fs-b", 0).unwrap();
    println!("MOUNT SEMANTICS PASS");

    mnt("tmpfs", "/tmp/pivot", "tmpfs", 0, "").unwrap();
    fs::write("/tmp/pivot/boot.marker", "new root").unwrap();
    fs::copy("/bin/mount-check", "/tmp/pivot/mount-check").unwrap();
    fs::set_permissions("/tmp/pivot/mount-check", fs::Permissions::from_mode(0o755)).unwrap();
    for name in ["dev", "proc", "sys", "run"] {
        let dst = format!("/tmp/pivot/{name}");
        fs::create_dir(&dst).unwrap();
        mnt(&format!("/{name}"), &dst, "", move_mount, "").unwrap();
    }
    env::set_current_dir("/tmp/pivot").unwrap();
    let dot = cs(".");
    // SAFETY: Both arguments to AArch64 pivot_root are live C strings.
    call(unsafe { syscall(41, dot.as_ptr(), dot.as_ptr()) }).unwrap();
    unmount(".", detach).unwrap();
    env::set_current_dir("/").unwrap();
    assert_eq!(fs::read_to_string("/boot.marker").unwrap(), "new root");
    assert_eq!(
        fs::read_link("/proc/1/root").unwrap().to_str().unwrap(),
        "/"
    );
    let table = fs::read_to_string("/proc/self/mountinfo").unwrap();
    assert!(table.lines().any(|line| line.contains(" / / rw - tmpfs ")));
    assert!(!table.lines().any(|line| line.contains(" - rootfs ")));
    let err = std::process::Command::new("/mount-check")
        .arg("--after-pivot")
        .exec();
    panic!("executing from the new root failed: {err}");
}
