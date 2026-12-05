//! Disposable guest fixture for writes and namespace operations on persistent SD data.

use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::Path,
    process::Command,
};

const DIRECTORIES: [&str; 4] = ["/home", "/var", "/usr/local", "/etc/local"];
const PROOF: &str = ".hatos-persistence";

unsafe extern "C" {
    fn umask(mode: u32) -> u32;
    fn setresuid(real: u32, effective: u32, saved: u32) -> i32;
    fn setresgid(real: u32, effective: u32, saved: u32) -> i32;
}

fn write_each() -> std::io::Result<()> {
    assert_eq!(fs::create_dir("/etc").unwrap_err().raw_os_error(), Some(17));
    assert_eq!(
        fs::create_dir("/etc/readonly-check")
            .unwrap_err()
            .raw_os_error(),
        Some(30)
    );
    // SAFETY: This fixture runs as a separate process in a disposable guest.
    unsafe { umask(0o027) };
    for base in DIRECTORIES {
        let dir = Path::new(base).join(PROOF);
        fs::create_dir(&dir)?;
        assert_eq!(fs::metadata(&dir)?.mode() & 0o777, 0o750);
        let payload = dir.join("payload");
        let first = dir.join("new");
        let mut file = File::create(&first)?;
        file.write_all(base.as_bytes())?;
        file.seek(SeekFrom::Start(8192))?;
        file.write_all(b"tail to truncate")?;
        file.set_len(8196)?;
        file.sync_data()?;
        assert_eq!(
            File::open(&first)?.set_len(0).unwrap_err().raw_os_error(),
            Some(9)
        );
        let mut victim = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&payload)?;
        victim.write_all(b"old target")?;
        fs::rename(&first, &payload)?;
        assert_eq!(victim.metadata()?.nlink(), 0);
        victim.seek(SeekFrom::Start(0))?;
        let mut old = String::new();
        victim.read_to_string(&mut old)?;
        assert_eq!(old, "old target");
        drop(victim);
        fs::set_permissions(&payload, fs::Permissions::from_mode(0o640))?;
        symlink("payload", dir.join("link"))?;
        let scratch = dir.join("scratch");
        fs::create_dir(&scratch)?;
        fs::remove_dir(&scratch)?;
        File::open(&dir)?.sync_all()?;
    }
    let sticky = Path::new("/home").join(PROOF).join("sticky");
    // The group remains unable to modify payloads, but can search for the
    // sticky directory exercise.
    fs::set_permissions(sticky.parent().unwrap(), fs::Permissions::from_mode(0o755))?;
    fs::create_dir(&sticky)?;
    File::create(sticky.join("root-owned"))?.sync_all()?;
    fs::set_permissions(&sticky, fs::Permissions::from_mode(0o1777))?;
    assert!(
        Command::new("/bin/ext4-persist-check")
            .arg("denied")
            .status()?
            .success()
    );
    File::open(&sticky)?.sync_all()?;
    verify_each()
}

fn verify_dac() -> std::io::Result<()> {
    // SAFETY: This dedicated child permanently drops its root UID and GID.
    assert_eq!(unsafe { setresgid(1000, 1000, 1000) }, 0);
    // SAFETY: All three UID values are ordinary unprivileged numeric IDs.
    assert_eq!(unsafe { setresuid(1000, 1000, 1000) }, 0);
    let dir = Path::new("/home").join(PROOF);
    assert_eq!(
        File::create(dir.join("denied")).unwrap_err().raw_os_error(),
        Some(13)
    );
    let sticky = dir.join("sticky");
    let root = sticky.join("root-owned");
    let own = sticky.join("owned");
    let file = File::create(&own)?;
    assert_eq!(file.metadata()?.uid(), 1000);
    assert_eq!(file.metadata()?.gid(), 1000);
    assert_eq!(fs::remove_file(&root).unwrap_err().raw_os_error(), Some(1));
    assert_eq!(fs::rename(&own, &root).unwrap_err().raw_os_error(), Some(1));
    fs::remove_file(&own)
}

fn verify_each() -> std::io::Result<()> {
    for base in DIRECTORIES {
        let dir = Path::new(base).join(PROOF);
        let payload = dir.join("payload");
        let data = fs::read(dir.join("link"))?;
        assert_eq!(&data[..base.len()], base.as_bytes());
        assert_eq!(&data[8192..], b"tail");
        assert!(data[base.len()..8192].iter().all(|&byte| byte == 0));
        let info = fs::metadata(&payload)?;
        assert_eq!(info.mode() & 0o777, 0o640);
        assert_eq!(info.dev(), (179 << 8) | 4);
        assert_eq!(info.len(), 8196);
        assert!(!dir.join("new").exists());
        assert!(!dir.join("scratch").exists());
    }
    Ok(())
}

fn main() -> std::io::Result<()> {
    assert!(
        fs::read_to_string("/proc/cmdline")?
            .split_whitespace()
            .any(|arg| arg == "hatos.disposable_vm=1")
    );
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("write") => {
            write_each()?;
            println!("RUST EXT4 FOUR PERSISTENT PATHS WRITTEN");
        }
        Some("verify") => {
            let generation = args.next().expect("expected the rebuilt root generation");
            assert_eq!(
                fs::read_to_string("/etc/generation")?.trim_end(),
                generation
            );
            verify_each()?;
            println!("RUST EXT4 FOUR PERSISTENT PATHS VERIFIED");
        }
        Some("denied") => verify_dac()?,
        _ => panic!("expected write or verify"),
    }
    Ok(())
}
