//! Shared fixtures: small HATOS-shaped images built with the real tools.

use std::{
    fs::{self, File},
    io,
    os::{fd::AsRawFd, unix::fs::FileExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use crate::{
    install::{BuildArgs, Outcome, run_build},
    mbr::{PartKind, Partition},
    sparse::sha256_file,
};

pub const MIB: u64 = 1024 * 1024;
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A scratch directory removed when dropped (kept when the test panicked, for inspection).
pub struct TestDir(pub PathBuf);

impl TestDir {
    /// A directory that did not exist before (a leftover of an earlier run
    /// with the same pid and counter is never reused).
    pub fn new(name: &str) -> Self {
        let root = crate::testing::fixtures_dir().join("hatos-image-tests");
        fs::create_dir_all(&root).unwrap();
        let dir = tempfile::Builder::new()
            .prefix(&format!(
                "{}-{}-{name}-",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ))
            .tempdir_in(&root)
            .unwrap()
            .keep();
        Self(dir)
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

/// A small layout: p1 64 MiB FAT32, p2 16 MiB ext4, p3 4 MiB swap, p4 `p4_mib` ext4.
pub fn small_parts(p4_mib: u64) -> ([Partition; 4], u64) {
    let sectors = |mib: u64| u32::try_from(mib * MIB / 512).unwrap();
    let p1 = Partition {
        start_lba: 2048,
        sectors: sectors(64),
        kind: PartKind::Fat32Lba,
    };
    let p2 = Partition {
        start_lba: p1.start_lba + p1.sectors,
        sectors: sectors(16),
        kind: PartKind::Linux,
    };
    let p3 = Partition {
        start_lba: p2.start_lba + p2.sectors,
        sectors: sectors(4),
        kind: PartKind::LinuxSwap,
    };
    let p4 = Partition {
        start_lba: p3.start_lba + p3.sectors,
        sectors: sectors(p4_mib),
        kind: PartKind::Linux,
    };
    let size = p4.end() + MIB;
    ([p1, p2, p3, p4], size)
}

pub struct Env {
    pub dir: TestDir,
    pub args: BuildArgs,
    pub parts: [Partition; 4],
    pub size: u64,
}

pub const ROOT_LIST: &str = "dir /etc 755 0 0\nfile /etc/hostname {HOSTNAME} 644 0 0\ndir /usr/bin 755 0 0\nslink /bin usr/bin 777 0 0\ndir /home 755 0 0\ndir /var 755 0 0\ndir /tmp 1777 0 0\n";

pub fn env_with(name: &str, p4_mib: u64) -> Env {
    let dir = TestDir::new(name);
    let hostname = dir.path("hostname.src");
    fs::write(&hostname, "hatos\n").unwrap();
    let list = dir.path("rootfs.list");
    fs::write(
        &list,
        ROOT_LIST.replace("{HOSTNAME}", hostname.to_str().unwrap()),
    )
    .unwrap();
    let layout = dir.path("data-layout");
    fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/data-layout"),
        &layout,
    )
    .unwrap();
    let generation = dir.path("generation");
    fs::write(&generation, "gen-0001\n").unwrap();
    let kernel = dir.path("kernel8.img");
    fs::write(&kernel, vec![0x5a_u8; 70_000]).unwrap();
    let mut args = BuildArgs::new(dir.path("hatos-sd.img"), list, layout);
    args.boot_files = vec![
        ("generation".into(), generation),
        ("kernel8.img".into(), kernel),
    ];
    let (parts, size) = small_parts(p4_mib);
    Env {
        dir,
        args,
        parts,
        size,
    }
}

pub fn env(name: &str) -> Env {
    env_with(name, 16)
}

impl Env {
    pub fn build(&self) -> io::Result<Outcome> {
        run_build(&self.args, &self.parts, self.size, 4, &mut |_| {})
    }

    pub fn build_collecting(&self) -> io::Result<(Outcome, Vec<String>)> {
        let mut warnings = Vec::new();
        let outcome = run_build(&self.args, &self.parts, self.size, 4, &mut |w| {
            warnings.push(w.to_owned());
        })?;
        Ok((outcome, warnings))
    }

    pub fn image(&self) -> &Path {
        &self.args.image
    }

    pub fn hash(&self) -> String {
        sha256_file(&File::open(self.image()).unwrap()).unwrap()
    }
}

/// Write `bytes` at `offset` of `path`.
pub fn poke(path: &Path, offset: u64, bytes: &[u8]) {
    let f = fs::OpenOptions::new().write(true).open(path).unwrap();
    f.write_all_at(bytes, offset).unwrap();
}

pub fn peek(path: &Path, offset: u64, len: usize) -> Vec<u8> {
    let f = File::open(path).unwrap();
    let mut buf = vec![0_u8; len];
    f.read_exact_at(&mut buf, offset).unwrap();
    buf
}

/// Take an open-file-description lock of `ltype` over `[start, start + len)` (len 0 = to the end).
#[expect(unsafe_code, reason = "fcntl(2) F_OFD_SETLK has no safe std wrapper")]
pub fn ofd_lock(file: &File, ltype: libc::c_int, start: i64, len: i64) {
    // SAFETY: a zeroed `flock` is valid; the fields the call reads are set below.
    let mut request: libc::flock = unsafe { std::mem::zeroed() };
    request.l_type = i16::try_from(ltype).unwrap();
    request.l_whence = i16::try_from(libc::SEEK_SET).unwrap();
    request.l_start = start;
    request.l_len = len;
    // SAFETY: the descriptor is valid and `request` outlives the call.
    let r = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &raw const request) };
    assert_eq!(r, 0, "{}", io::Error::last_os_error());
}

/// The pid of a process that has exited.
pub fn dead_pid() -> u32 {
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

/// Run `debugfs -R request image` and return its output.
pub fn debugfs(request: &str, image: &Path) -> String {
    let out = std::process::Command::new("debugfs")
        .args(["-R", request])
        .arg(image)
        .output()
        .unwrap();
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}
