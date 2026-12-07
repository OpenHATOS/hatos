use std::{
    cell::Cell,
    ffi::OsStr,
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{Arc, Barrier, mpsc},
};

use super::support::{Env, MIB, TestDir, dead_pid, debugfs, env, env_with, ofd_lock, peek, poke};
use crate::{
    install::current_euid,
    probe::{VolumeState, probe_data, read_generation_of},
    repair::{
        CHECK_ARGS, CheckerMode, ExtractScopeKind, PreFsckLockMode, PublishFs, REPAIR_ARGS, RealFs,
        RepairMode, RepairOutcome, SimulatedCrash, checker_args, extract_partition, extract_range,
        extract_range_with, extract_scope_tag, fsck, fsck_real, fsck_real_gated,
        open_and_lock_pre_fsck, parse_extract_stage_file_name, parse_extract_stage_name,
        real_e2fsck, reclaim_stale_extract_stages_with,
    },
    sparse::{ranges_equal, sha256_file},
    testing::{CorruptOp, corrupt_for_test},
};

/// Where the fake checker's marker and the pre-corruption junk live inside p4.
const JUNK: u64 = 12 * MIB;
const MARK: u64 = 13 * MIB;

fn fixture(name: &str) -> Env {
    let env = env(name);
    env.build().unwrap();
    poke(env.image(), env.parts[3].offset() + JUNK, &[0xaa; 4096]);
    env
}

fn hash_of(path: &Path) -> String {
    sha256_file(&File::open(path).unwrap()).unwrap()
}

/// p4 of `env`'s image as a plain file.
fn extract_p4(env: &Env) -> PathBuf {
    let out = env.dir.path("p4.extract");
    extract_partition(&File::open(env.image()).unwrap(), 4, &out).unwrap();
    out
}

/// The block number of the first directory block of `path` in p4.
fn dir_block(env: &Env, path: &str) -> u64 {
    let text = debugfs(&format!("bmap {path} 0"), &extract_p4(env));
    text.lines()
        .rev()
        .find_map(|l| l.trim().parse().ok())
        .unwrap_or_else(|| panic!("no block for {path}: {text}"))
}

/// A fixture whose `/home` directory block is zeroed: `e2fsck -fn` fails on it.
/// Returns the environment, the block's offset inside p4 and its original bytes.
fn damaged_directory_fixture(name: &str) -> (Env, u64, Vec<u8>) {
    let env = fixture(name);
    let at = dir_block(&env, "/home") * 4096;
    let original = peek(env.image(), env.parts[3].offset() + at, 4096);
    assert!(original.iter().any(|&b| b != 0), "a real directory block");
    assert_eq!(
        real_e2fsck(&extract_p4(&env), CheckerMode::Check).unwrap(),
        0
    );
    poke(env.image(), env.parts[3].offset() + at, &[0; 4096]);
    assert_ne!(
        real_e2fsck(&extract_p4(&env), CheckerMode::Check).unwrap(),
        0,
        "the zeroed directory block is a real corruption"
    );
    (env, at, original)
}

fn ino(path: &Path) -> u64 {
    fs::metadata(path).unwrap().ino()
}

fn with(image: &Path, suffix: &str) -> PathBuf {
    let mut s = image.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

fn names(dir: &TestDir) -> Vec<String> {
    let mut all: Vec<String> = fs::read_dir(&dir.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    all.sort();
    all
}

fn p4_bytes(path: &Path, offset: u64, len: usize) -> Vec<u8> {
    peek(path, offset, len)
}

/// A checker that "repairs" by zeroing the junk block and writing `tag` at the marker block.
fn repairer<'a>(
    tag: &'a Cell<u8>,
    modes: &'a std::cell::RefCell<Vec<CheckerMode>>,
) -> impl FnMut(&Path, CheckerMode) -> io::Result<i32> + 'a {
    move |path, mode| {
        modes.borrow_mut().push(mode);
        if mode == CheckerMode::Repair {
            tag.set(tag.get() + 1);
            poke(path, JUNK, &[0; 4096]);
            poke(path, MARK, &[tag.get(); 4096]);
            return Ok(1);
        }
        Ok(0)
    }
}

/// Like [`repairer`], but "repairs" by restoring the directory block at `dir_at`
/// and verifies with the real `e2fsck -fn`, so acceptance proves the directory is sound.
fn directory_repairer<'a>(
    dir_at: u64,
    original: &'a [u8],
    modes: &'a std::cell::RefCell<Vec<CheckerMode>>,
) -> impl FnMut(&Path, CheckerMode) -> io::Result<i32> + 'a {
    move |path, mode| {
        modes.borrow_mut().push(mode);
        if mode == CheckerMode::Repair {
            poke(path, dir_at, original);
            poke(path, JUNK, &[0; 4096]);
            poke(path, MARK, &[1; 4096]);
            return Ok(1);
        }
        real_e2fsck(path, CheckerMode::Check)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Error,
    Crash,
}

/// Real operations that record themselves and fail on request.
#[derive(Default)]
struct Faulty {
    ops: Vec<String>,
    fail_op: Option<(&'static str, usize, Kind)>,
    fail_step: Option<(u8, Kind)>,
    seen: std::collections::HashMap<&'static str, usize>,
}

impl Faulty {
    fn failing(op: &'static str, nth: usize, kind: Kind) -> Self {
        Self {
            fail_op: Some((op, nth, kind)),
            ..Self::default()
        }
    }

    fn at_step(step: u8, kind: Kind) -> Self {
        Self {
            fail_step: Some((step, kind)),
            ..Self::default()
        }
    }

    fn inject(kind: Kind, what: &str) -> io::Error {
        match kind {
            Kind::Error => io::Error::other(format!("injected failure at {what}")),
            Kind::Crash => io::Error::other(SimulatedCrash),
        }
    }

    fn gate(&mut self, op: &'static str, text: String) -> io::Result<()> {
        let n = self.seen.entry(op).or_insert(0);
        *n += 1;
        self.ops.push(text);
        match self.fail_op {
            Some((o, nth, kind)) if o == op && nth == *n => Err(Self::inject(kind, op)),
            _ => Ok(()),
        }
    }
}

fn base(p: &Path) -> String {
    p.file_name().unwrap().to_string_lossy().into_owned()
}

impl PublishFs for Faulty {
    fn fsync_file(&mut self, file: &File) -> io::Result<()> {
        self.gate("fsync_file", "fsync_file(clone)".into())?;
        RealFs.fsync_file(file)
    }

    fn link(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        self.gate("link", format!("link({} -> {})", base(from), base(to)))?;
        RealFs.link(from, to)
    }

    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        self.gate("rename", format!("rename({} -> {})", base(from), base(to)))?;
        RealFs.rename(from, to)
    }

    fn rename_noreplace(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        self.gate(
            "rename_noreplace",
            format!("rename_noreplace({} -> {})", base(from), base(to)),
        )?;
        RealFs.rename_noreplace(from, to)
    }

    fn unlink(&mut self, path: &Path) -> io::Result<()> {
        self.gate("unlink", format!("unlink({})", base(path)))?;
        RealFs.unlink(path)
    }

    fn fsync_dir(&mut self, dir: &Path) -> io::Result<()> {
        self.gate("fsync_dir", "fsync_dir".into())?;
        RealFs.fsync_dir(dir)
    }

    fn step_done(&mut self, step: u8) -> io::Result<()> {
        match self.fail_step {
            Some((s, kind)) if s == step => Err(Self::inject(kind, &format!("step {step}"))),
            _ => Ok(()),
        }
    }
}

/// Run a repair with the marker-writing checker.
fn repair_with(env: &Env, fs: &mut impl PublishFs, tag: &Cell<u8>) -> io::Result<RepairOutcome> {
    let modes = std::cell::RefCell::new(Vec::new());
    fsck(env.image(), RepairMode::Repair, repairer(tag, &modes), fs)
}

/// Rename the staging files a crashed run of this process left to a dead pid's names.
fn age_staging(image: &Path, dead: u32) {
    let me = std::process::id().to_string();
    let name = base(image);
    for item in fs::read_dir(image.parent().unwrap()).unwrap() {
        let item = item.unwrap();
        let file = item.file_name().to_string_lossy().into_owned();
        for marker in [".fsck-", ".pre-fsck.new-"] {
            let prefix = format!("{name}{marker}{me}");
            if let Some(rest) = file.strip_prefix(&prefix) {
                fs::rename(
                    item.path(),
                    item.path()
                        .with_file_name(format!("{name}{marker}{dead}{rest}")),
                )
                .unwrap();
            }
        }
    }
}

mod positive {
    use super::*;

    #[test]
    fn fsck_repairs_a_clone_and_publishes_atomically() {
        let (env, dir_at, original_dir) = damaged_directory_fixture("fsck-ok");
        let image = env.image().to_path_buf();
        let original = File::open(&image).unwrap();
        let (ino0, hash0) = (ino(&image), hash_of(&image));
        let saved = env.dir.path("repaired.p4");
        let modes = std::cell::RefCell::new(Vec::new());
        let mut checker = directory_repairer(dir_at, &original_dir, &modes);
        let outcome = fsck(
            &image,
            RepairMode::Repair,
            |p, m| {
                let r = checker(p, m);
                if m == CheckerMode::Repair {
                    fs::copy(p, &saved).unwrap();
                }
                r
            },
            &mut RealFs,
        )
        .unwrap();
        assert_eq!(outcome, RepairOutcome::Repaired { checker_exit: 1 });
        assert_eq!(
            *modes.borrow(),
            [CheckerMode::Repair, CheckerMode::Check],
            "verification ran the real checker on the written-back clone"
        );
        assert_ne!(ino(&image), ino0, "the path names the clone now");
        assert_eq!(
            sha256_file(&original).unwrap(),
            hash0,
            "the old inode is unchanged"
        );
        let pre = with(&image, ".pre-fsck");
        assert_eq!(ino(&pre), ino0);
        assert_eq!(hash_of(&pre), hash0);
        // p4 equals the repaired copy byte for byte; everything else equals the original.
        let new = File::open(&image).unwrap();
        let p4 = env.parts[3];
        let out = env.dir.path("p4.out");
        extract_partition(&new, 4, &out).unwrap();
        assert_eq!(hash_of(&out), hash_of(&saved));
        assert!(ranges_equal(&new, &original, 0, p4.offset()).unwrap());
        let len = new.metadata().unwrap().len();
        assert!(ranges_equal(&new, &original, p4.end(), len - p4.end()).unwrap());
        // The directory is restored and the volume really passes e2fsck; the zeroed
        // junk block reads back as zero and the marker is there.
        assert_eq!(p4_bytes(&image, p4.offset() + dir_at, 4096), original_dir);
        assert_eq!(real_e2fsck(&out, CheckerMode::Check).unwrap(), 0);
        assert_eq!(p4_bytes(&image, p4.offset() + JUNK, 4096), vec![0; 4096]);
        assert_eq!(p4_bytes(&image, p4.offset() + MARK, 4096), vec![1; 4096]);
        assert_eq!(probe_data(&new, &p4).unwrap().state, VolumeState::Clean);
        assert_eq!(
            names(&env.dir)
                .iter()
                .filter(|n| n.contains(".fsck-") || n.contains("new-"))
                .count(),
            0,
            "{:?}",
            names(&env.dir)
        );
    }

    #[test]
    fn publish_is_ordered() {
        let env = fixture("fsck-order");
        let tag = Cell::new(0);
        let mut fake = Faulty::default();
        repair_with(&env, &mut fake, &tag).unwrap();
        let pid = std::process::id();
        let name = "hatos-sd.img";
        assert_eq!(
            fake.ops,
            [
                "fsync_file(clone)".to_owned(),
                format!("link({name} -> {name}.pre-fsck.new-{pid})"),
                // The staged rollback link is durable before the image is replaced ...
                "fsync_dir".to_owned(),
                format!("rename({name}.fsck-{pid} -> {name})"),
                // ... the new image is durable before the rollback is renamed into place ...
                "fsync_dir".to_owned(),
                format!("rename({name}.pre-fsck.new-{pid} -> {name}.pre-fsck)"),
                // ... and the final state is durable.
                "fsync_dir".to_owned(),
            ]
        );
        assert!(
            fake.ops.iter().all(|o| !o.starts_with("unlink")),
            "an existing .pre-fsck is never removed"
        );
    }

    #[test]
    fn a_pending_image_rename_is_durable_before_the_rollback_is_replaced() {
        let env = fixture("fsck-pending-sync");
        let tag = Cell::new(0);
        // fsync_dir #2 follows the image rename: the rename may not be durable.
        repair_with(
            &env,
            &mut Faulty::failing("fsync_dir", 2, Kind::Error),
            &tag,
        )
        .unwrap_err();
        let mut next = Faulty::default();
        repair_with(&env, &mut next, &tag).unwrap();
        let pid = std::process::id();
        let name = "hatos-sd.img";
        let promote = format!("rename({name}.pre-fsck.new-{pid} -> {name}.pre-fsck)");
        let at = next.ops.iter().position(|o| *o == promote).unwrap();
        assert_eq!(
            next.ops[..at],
            ["fsync_dir".to_owned()],
            "the directory is synced before the pending link replaces .pre-fsck: {:?}",
            next.ops
        );
    }

    #[expect(unsafe_code, reason = "umask(2) has no safe std wrapper")]
    fn set_umask(mask: libc::mode_t) -> libc::mode_t {
        // SAFETY: umask only swaps the process file-creation mask.
        unsafe { libc::umask(mask) }
    }

    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn a_repair_keeps_the_image_mode_and_stages_it_privately() {
        use std::os::unix::fs::PermissionsExt;
        let env = fixture("fsck-mode");
        fs::set_permissions(env.image(), fs::Permissions::from_mode(0o664)).unwrap();
        let clone = with(env.image(), &format!(".fsck-{}", std::process::id()));
        let staged = Cell::new(None);
        let (tag, modes) = (Cell::new(0), std::cell::RefCell::new(Vec::new()));
        let mut checker = repairer(&tag, &modes);
        // A restrictive umask must not narrow the published image's mode.
        let old = set_umask(0o077);
        let result = fsck(
            env.image(),
            RepairMode::Repair,
            |p, m| {
                staged.set(Some(mode_of(&clone)));
                checker(p, m)
            },
            &mut RealFs,
        );
        set_umask(old);
        result.unwrap();
        assert_eq!(
            staged.get(),
            Some(0o600),
            "the clone is private while it is staged"
        );
        assert_eq!(mode_of(env.image()), 0o664);
    }

    /// Records, at step 7, whether the image is still locked and the staging names are gone.
    struct Step7 {
        image: PathBuf,
        seen: Option<(bool, bool, bool)>,
    }

    impl PublishFs for Step7 {
        fn fsync_file(&mut self, file: &File) -> io::Result<()> {
            RealFs.fsync_file(file)
        }
        fn link(&mut self, from: &Path, to: &Path) -> io::Result<()> {
            RealFs.link(from, to)
        }
        fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
            RealFs.rename(from, to)
        }
        fn unlink(&mut self, path: &Path) -> io::Result<()> {
            RealFs.unlink(path)
        }
        fn fsync_dir(&mut self, dir: &Path) -> io::Result<()> {
            RealFs.fsync_dir(dir)
        }
        fn step_done(&mut self, step: u8) -> io::Result<()> {
            if step == 7 {
                let pid = std::process::id();
                self.seen = Some((
                    crate::lock::lock_image(&self.image).is_err(),
                    with(&self.image, &format!(".fsck-{pid}")).exists(),
                    with(&self.image, &format!(".fsck-{pid}.p4")).exists(),
                ));
            }
            Ok(())
        }
    }

    #[test]
    fn staging_is_removed_while_the_published_image_is_still_locked() {
        let env = fixture("fsck-cleanup-locked");
        let (tag, modes) = (Cell::new(0), std::cell::RefCell::new(Vec::new()));
        for mode in [RepairMode::Repair, RepairMode::Check, RepairMode::Rollback] {
            let mut fs = Step7 {
                image: env.image().to_path_buf(),
                seen: None,
            };
            fsck(env.image(), mode, repairer(&tag, &modes), &mut fs).unwrap();
            assert_eq!(
                fs.seen,
                Some((true, false, false)),
                "{mode:?}: (image locked, clone left, .p4 left) after cleanup"
            );
        }
    }

    #[test]
    fn fsck_uses_the_documented_checker_commands() {
        // `-j /dev/null`: an external journal is never looked up on the host.
        assert_eq!(REPAIR_ARGS, ["-f", "-y", "-j", "/dev/null"]);
        assert_eq!(CHECK_ARGS, ["-f", "-n", "-j", "/dev/null"]);
        assert_eq!(checker_args(CheckerMode::Repair), REPAIR_ARGS);
        assert_eq!(checker_args(CheckerMode::Check), CHECK_ARGS);
        let env = fixture("fsck-cmds");
        let tag = Cell::new(0);
        let modes = std::cell::RefCell::new(Vec::new());
        fsck(
            env.image(),
            RepairMode::Repair,
            repairer(&tag, &modes),
            &mut RealFs,
        )
        .unwrap();
        assert_eq!(
            *modes.borrow(),
            [CheckerMode::Repair, CheckerMode::Check],
            "repair, then verification with -fn"
        );
        modes.borrow_mut().clear();
        let out = fsck(
            env.image(),
            RepairMode::Check,
            repairer(&tag, &modes),
            &mut RealFs,
        )
        .unwrap();
        assert_eq!(*modes.borrow(), [CheckerMode::Check]);
        assert_eq!(
            out,
            RepairOutcome::Checked {
                checker_exit: 0,
                notice: None
            }
        );
    }

    #[test]
    fn fsck_rollback_restores_the_kept_original() {
        let env = fixture("fsck-rollback");
        let image = env.image().to_path_buf();
        let hash0 = hash_of(&image);
        let tag = Cell::new(0);
        repair_with(&env, &mut RealFs, &tag).unwrap();
        assert_ne!(hash_of(&image), hash0);
        let modes = std::cell::RefCell::new(Vec::new());
        let out = fsck(
            &image,
            RepairMode::Rollback,
            repairer(&tag, &modes),
            &mut RealFs,
        )
        .unwrap();
        assert_eq!(out, RepairOutcome::RolledBack);
        assert_eq!(hash_of(&image), hash0);
        assert!(!with(&image, ".pre-fsck").exists());
        assert!(modes.borrow().is_empty(), "rollback never runs the checker");
        // With nothing kept, rollback refuses.
        let e = fsck(
            &image,
            RepairMode::Rollback,
            repairer(&tag, &modes),
            &mut RealFs,
        )
        .unwrap_err();
        assert!(e.to_string().contains("no rollback"), "{e}");
    }

    #[test]
    fn stale_staging_of_a_dead_process_is_removed() {
        let env = fixture("fsck-stale");
        let image = env.image().to_path_buf();
        let dead = dead_pid();
        let live = std::os::unix::process::parent_id();
        let mine = std::process::id();
        let stale = [format!("{dead}"), format!("{dead}.p4")];
        for s in &stale {
            fs::write(with(&image, &format!(".fsck-{s}")), "stale").unwrap();
        }
        let kept = [format!("{live}"), format!("{live}.p4"), format!("{mine}x")];
        // Names that are not staging, and a clone of a dead process whose lock is still held, stay.
        for k in &kept {
            fs::write(with(&image, &format!(".fsck-{k}")), "live").unwrap();
        }
        let locked = with(&image, &format!(".fsck-{}", dead_pid()));
        fs::write(&locked, "locked").unwrap();
        let holder = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&locked)
            .unwrap();
        ofd_lock(&holder, libc::F_WRLCK, 0, 0);
        let locked_p4 = with(&image, &format!(".fsck-{}.p4", dead_pid()));
        fs::write(&locked_p4, "locked p4").unwrap();
        let holder_p4 = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&locked_p4)
            .unwrap();
        ofd_lock(&holder_p4, libc::F_WRLCK, 0, 0);
        fs::write(with(&image, ".fsck-notapid"), "other").unwrap();
        // HATOS: only the exact clone name and its `.p4` are staging; a dead
        // pid followed by anything else is someone else's file.
        let foreign = [
            format!("{dead}-backup"),
            format!("{dead}.p4.old"),
            format!("{dead}x"),
            // A spelling the tool never generates for that pid.
            format!("0{dead}"),
            format!("0{dead}.p4"),
            format!("+{dead}"),
        ];
        for f in &foreign {
            fs::write(with(&image, &format!(".fsck-{f}")), "keep").unwrap();
        }
        let tag = Cell::new(0);
        let modes = std::cell::RefCell::new(Vec::new());
        fsck(
            &image,
            RepairMode::Check,
            repairer(&tag, &modes),
            &mut RealFs,
        )
        .unwrap();
        for s in &stale {
            assert!(!with(&image, &format!(".fsck-{s}")).exists(), "{s}");
        }
        for k in &kept {
            assert!(with(&image, &format!(".fsck-{k}")).exists(), "{k}");
        }
        assert!(locked.exists(), "a held lock protects a clone");
        assert!(locked_p4.exists(), "a held lock protects a .p4 copy");
        assert_eq!(fs::read(&locked_p4).unwrap(), b"locked p4");
        assert!(with(&image, ".fsck-notapid").exists());
        for f in &foreign {
            assert_eq!(
                fs::read(with(&image, &format!(".fsck-{f}"))).unwrap(),
                b"keep",
                "{f}"
            );
        }
    }

    #[test]
    fn staging_of_another_image_sharing_a_lossy_name_is_kept() {
        use std::os::unix::ffi::OsStrExt;
        let env = fixture("fsck-lossy");
        // Two distinct byte names that print the same with lossy conversion.
        let image = env.dir.path("disk\u{fffd}.img");
        fs::rename(env.image(), &image).unwrap();
        let other = env.dir.0.join(std::ffi::OsStr::from_bytes(b"disk\xff.img"));
        let dead = dead_pid();
        let theirs = with(&other, &format!(".fsck-{dead}"));
        fs::write(&theirs, "theirs").unwrap();
        fsck(&image, RepairMode::Check, |_, _| Ok(0), &mut RealFs).unwrap();
        assert_eq!(fs::read(&theirs).unwrap(), b"theirs");
    }

    #[test]
    fn a_symlinked_image_is_refused() {
        let env = fixture("fsck-symlink");
        let link = env.dir.path("link.img");
        std::os::unix::fs::symlink(env.image(), &link).unwrap();
        let before = hash_of(env.image());
        for mode in [RepairMode::Repair, RepairMode::Check, RepairMode::Rollback] {
            let e = fsck(&link, mode, |_, _| Ok(0), &mut RealFs).unwrap_err();
            assert!(e.to_string().contains("symbolic link"), "{mode:?}: {e}");
        }
        assert_eq!(hash_of(env.image()), before);
        assert!(!with(&link, ".pre-fsck").exists());
    }

    #[test]
    fn a_failed_sync_after_publication_says_what_is_in_place() {
        let env = fixture("fsck-sync-after");
        let before = hash_of(env.image());
        let tag = Cell::new(0);
        // fsync_dir #2 follows the image rename; the rollback link is still pending.
        let mut fs2 = Faulty::failing("fsync_dir", 2, Kind::Error);
        let e = repair_with(&env, &mut fs2, &tag).unwrap_err().to_string();
        assert!(e.contains("is published"), "{e}");
        assert!(e.contains("pre-fsck.new-"), "{e}");
        assert!(e.contains("durab"), "{e}");
        // A check reports the pending publication and finishes nothing ...
        let checked = fsck(env.image(), RepairMode::Check, |_, _| Ok(0), &mut RealFs).unwrap();
        assert!(
            matches!(checked, RepairOutcome::Checked { notice: Some(ref n), .. } if n.contains("pending")),
            "{checked:?}"
        );
        assert!(!with(env.image(), ".pre-fsck").exists());
        // ... and a rollback finishes it and restores the pre-repair image.
        let out = fsck(env.image(), RepairMode::Rollback, |_, _| Ok(0), &mut RealFs).unwrap();
        assert_eq!(out, RepairOutcome::RolledBack);
        assert_eq!(hash_of(env.image()), before);
        assert!(!names(&env.dir).iter().any(|n| n.contains(".new-")));
        let env = fixture("fsck-sync-last");
        // fsync_dir #3 follows the rollback rename: both are in place.
        let mut fs3 = Faulty::failing("fsync_dir", 3, Kind::Error);
        let e = repair_with(&env, &mut fs3, &tag).unwrap_err().to_string();
        assert!(e.contains("rollback are in place"), "{e}");
        assert!(e.contains("durab"), "{e}");
        assert!(with(env.image(), ".pre-fsck").exists());
        // A rollback whose directory sync fails says the restore happened.
        let mut fs4 = Faulty::failing("fsync_dir", 1, Kind::Error);
        let e = fsck(env.image(), RepairMode::Rollback, |_, _| Ok(0), &mut fs4)
            .unwrap_err()
            .to_string();
        assert!(e.contains("restored"), "{e}");
        assert!(e.contains("durab"), "{e}");
    }

    #[test]
    fn own_pid_staging_held_by_another_description_is_not_removed() {
        let env = fixture("fsck-own-held");
        let image = env.image().to_path_buf();
        let before = hash_of(&image);
        for suffix in [
            format!(".fsck-{}.p4", std::process::id()),
            format!(".fsck-{}", std::process::id()),
        ] {
            let leftover = with(&image, &suffix);
            fs::write(&leftover, "someone else's work").unwrap();
            let holder = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&leftover)
                .unwrap();
            ofd_lock(&holder, libc::F_WRLCK, 0, 0);
            for mode in [RepairMode::Repair, RepairMode::Check] {
                let tag = Cell::new(0);
                let modes = std::cell::RefCell::new(Vec::new());
                let e = fsck(&image, mode, repairer(&tag, &modes), &mut RealFs).unwrap_err();
                assert!(e.to_string().contains("held by another process"), "{e}");
                assert!(modes.borrow().is_empty(), "the checker never ran");
            }
            assert_eq!(fs::read(&leftover).unwrap(), b"someone else's work");
            assert_eq!(hash_of(&image), before);
            drop(holder);
            // Once the holder is gone the leftover is abandoned and removed.
            let tag = Cell::new(0);
            let modes = std::cell::RefCell::new(Vec::new());
            fsck(
                &image,
                RepairMode::Check,
                repairer(&tag, &modes),
                &mut RealFs,
            )
            .unwrap();
            assert!(!leftover.exists(), "{suffix}");
        }
    }

    #[test]
    fn corrupt_for_test_refuses_a_p4_too_small_for_a_superblock() {
        let env = env("corrupt-tiny");
        env.build().unwrap();
        // A table whose p4 is two sectors, in a file with plenty of bytes after it.
        let mut parts = env.parts;
        parts[3].sectors = 2;
        let tiny = env.dir.path("tiny.img");
        let mut bytes = vec![0xab_u8; usize::try_from(parts[3].offset() + 8192).unwrap()];
        bytes[..512].copy_from_slice(&crate::mbr::encode_mbr(&parts, 7));
        fs::write(&tiny, bytes).unwrap();
        let before = hash_of(&tiny);
        for op in [
            CorruptOp::ErrorState,
            CorruptOp::GrowBlocks,
            CorruptOp::TearSuperblock,
        ] {
            let e = corrupt_for_test(&tiny, &op).unwrap_err();
            assert!(e.to_string().contains("too small"), "{op:?}: {e}");
            assert_eq!(hash_of(&tiny), before, "{op:?}");
        }
    }

    #[test]
    fn a_script_that_fails_one_command_then_edits_changes_nothing() {
        let env = env("corrupt-partial");
        env.build().unwrap();
        let before = hash_of(env.image());
        let script = env.dir.path("partial.script");
        // The first command fails (debugfs prints `Value '4294967296' exceeds field uid
        // maximum 4294967295.` on stderr and still exits 0); the second is a valid edit
        // that must not be copied back.
        fs::write(&script, "sif / uid 4294967296\nsif / uid 1234\n").unwrap();
        let e = corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap_err();
        assert!(e.to_string().contains("exceeds field uid maximum"), "{e}");
        assert_eq!(hash_of(env.image()), before);
    }

    #[test]
    fn scripts_outside_the_allowlist_are_refused_before_debugfs_runs() {
        let env = env("corrupt-allowlist");
        env.build().unwrap();
        let before = hash_of(env.image());
        let data = env.dir.path("d.bin");
        fs::write(&data, vec![b'd'; 4096]).unwrap();
        let d = data.display();
        for (name, text, why) in [
            // debugfs prints `ea_rm: Usage: ...` only on stdout, exits 0 and applies the `sif`.
            ("ea-rm", "ea_rm\nsif / uid 1234\n".to_owned(), "line 1"),
            ("unknown", "sif / uid 1234\nclri <2>\n".to_owned(), "line 2"),
            ("jw-list", format!("jo -c\njw -b 12x {d}\njc\n"), "line 2"),
            ("jw-file", "jo -c\njw -b 900\njc\n".to_owned(), "line 2"),
            ("jw-no-jo", format!("jw -b 900 {d}\n"), "line 1"),
            ("jw-open", format!("jo -c\njw -b 900 {d}\n"), "never closed"),
        ] {
            let script = env.dir.path(&format!("{name}.script"));
            fs::write(&script, text).unwrap();
            let e = corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap_err();
            assert!(e.to_string().contains(why), "{name}: {e}");
            assert_eq!(hash_of(env.image()), before, "{name}");
        }
        assert_eq!(
            names(&env.dir)
                .iter()
                .filter(|n| n.contains(".corrupt-"))
                .count(),
            0
        );
    }

    #[test]
    fn a_script_with_stat_output_then_an_edit_is_applied() {
        let env = env("corrupt-stat-edit");
        env.build().unwrap();
        let before = hash_of(env.image());
        let script = env.dir.path("stat.script");
        // Normal `stat /` output (with `crtime:` lines) is not a failure.
        fs::write(&script, "stat /\nsif / uid 1234\n").unwrap();
        corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap();
        assert_ne!(hash_of(env.image()), before);
        assert!(debugfs("stat /", &extract_p4(&env)).contains("User:  1234"));
    }

    #[test]
    fn sif_through_two_names_of_one_inode_keeps_the_last_write() {
        let env = env("corrupt-alias-sif");
        env.build().unwrap();
        let script = env.dir.path("alias.script");
        // `/` and `<2>` are the same inode; the last write wins for both names.
        fs::write(&script, "sif / uid 1234\nsif <2> uid 4321\n").unwrap();
        corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap();
        assert!(debugfs("stat /", &extract_p4(&env)).contains("User:  4321"));
    }

    #[test]
    fn a_sif_target_is_resolved_when_its_command_runs() {
        let env = env("corrupt-inode-at-command");
        env.build().unwrap();
        let p4 = extract_p4(&env);
        let root_home = debugfs("stat /home/root", &p4);
        let at = root_home.find("Inode: ").unwrap() + "Inode: ".len();
        let ino: u64 = root_home[at..]
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        let script = env.dir.path("path-change.script");
        // The second edit makes `/home` a regular file, so `/home/root` no
        // longer resolves afterwards; the first edit still took effect.
        fs::write(&script, "sif /home/root uid 1234\nsif /home mode 0100644\n").unwrap();
        corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap();
        let p4 = extract_p4(&env);
        assert!(debugfs(&format!("stat <{ino}>"), &p4).contains("User:  1234"));
        assert!(debugfs("stat /home", &p4).contains("Type: regular"));
        no_corrupt_leftovers(&env);
        // In the other order the first edit breaks the second's lookup: refused.
        let env = super::env("corrupt-inode-gone");
        env.build().unwrap();
        let before = hash_of(env.image());
        let script = env.dir.path("path-gone.script");
        fs::write(&script, "sif /home mode 0100644\nsif /home/root uid 1234\n").unwrap();
        let e = corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap_err();
        assert!(e.to_string().contains("/home/root"), "{e}");
        assert_eq!(hash_of(env.image()), before, "neither edit is kept");
        no_corrupt_leftovers(&env);
    }

    #[test]
    fn a_journal_script_needs_a_clean_volume() {
        let env = env("corrupt-jo-errors");
        env.build().unwrap();
        corrupt_for_test(env.image(), &CorruptOp::ErrorState).unwrap();
        let before = hash_of(env.image());
        let block = env.dir.path("block");
        fs::write(&block, [0_u8; 4096]).unwrap();
        let script = env.dir.path("jo.script");
        fs::write(
            &script,
            format!("jo -c\njw -b 100 {}\njc\n", block.display()),
        )
        .unwrap();
        let e = corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap_err();
        assert!(e.to_string().contains("errors recorded"), "{e}");
        assert_eq!(hash_of(env.image()), before);
    }

    fn no_extract_staging(env: &Env) {
        assert_eq!(
            names(&env.dir)
                .iter()
                .filter(|n| n.starts_with(".hatos-extract-"))
                .count(),
            0
        );
    }

    #[test]
    fn an_exclusive_extract_that_fails_removes_its_own_file() {
        let env = fixture("extract-fail");
        let out = env.dir.path("work.p4");
        // A write-only descriptor passes the bounds check but cannot be read.
        let write_only = fs::OpenOptions::new()
            .write(true)
            .open(env.image())
            .unwrap();
        assert!(extract_range(&write_only, &env.parts[3], &out).is_err());
        assert!(!out.exists(), "the partial copy is gone");
        no_extract_staging(&env);
        // A name that already existed is never removed.
        fs::write(&out, "theirs").unwrap();
        let e = extract_range(&File::open(env.image()).unwrap(), &env.parts[3], &out).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&out).unwrap(), b"theirs");
        no_extract_staging(&env);
    }

    #[test]
    fn a_p4_that_names_an_external_journal_fails_the_checker_closed() {
        let env = fixture("external-journal");
        let p4 = extract_p4(&env);
        // Turn the internal journal into a reference to an external one.
        for request in [
            "ssv journal_inum 0",
            "ssv journal_uuid 0b5c3f4e-7d1a-4c2b-9e8f-1a2b3c4d5e6f",
            "ssv journal_dev 0x0801",
        ] {
            let out = std::process::Command::new("debugfs")
                .args(["-w", "-R", request])
                .arg(&p4)
                .output()
                .unwrap();
            assert!(out.status.success(), "{request}: {out:?}");
        }
        assert!(debugfs("stats", &p4).contains("Journal UUID:             0b5c3f4e"));
        for mode in [CheckerMode::Check, CheckerMode::Repair] {
            let exit = real_e2fsck(&p4, mode).unwrap();
            assert!(exit >= 4, "{mode:?}: exit {exit}");
        }
    }

    #[test]
    fn extract_range_does_not_publish_if_destination_appears_before_publish() {
        let env = fixture("extract-race-file");
        let out = env.dir.path("work.p4");
        let file = File::open(env.image()).unwrap();
        let e = extract_range_with(&file, &env.parts[3], &out, || {
            assert!(!out.exists(), "destination must not exist before publish");
            let stage_dirs: Vec<_> = names(&env.dir)
                .into_iter()
                .filter(|n| n.starts_with(".hatos-extract-"))
                .collect();
            assert_eq!(stage_dirs.len(), 1);
            let stage_mode = fs::metadata(env.dir.path(&stage_dirs[0])).unwrap().mode() & 0o777;
            assert_eq!(stage_mode, 0o700);
            fs::write(&out, "theirs").unwrap();
        })
        .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&out).unwrap(), b"theirs");
        no_extract_staging(&env);
    }

    #[test]
    fn extract_range_preserves_aliases_and_symlinks_without_clobber() {
        let env = fixture("extract-race-links");
        let image = env.image().to_path_buf();
        let before = hash_of(&image);
        let file = File::open(&image).unwrap();

        // Pre-existing hard link, symlink to image, and dangling symlink are preserved.
        let hard = env.dir.path("pre-hard.p4");
        fs::hard_link(&image, &hard).unwrap();
        let sym = env.dir.path("pre-sym.p4");
        std::os::unix::fs::symlink(&image, &sym).unwrap();
        let dangling = env.dir.path("pre-dangling.p4");
        std::os::unix::fs::symlink(env.dir.path("missing-target"), &dangling).unwrap();
        for existing in [&hard, &sym, &dangling] {
            let e = extract_range(&file, &env.parts[3], existing).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::AlreadyExists, "{existing:?}: {e}");
            assert!(fs::symlink_metadata(existing).is_ok(), "{existing:?}");
            no_extract_staging(&env);
        }
        assert!(fs::symlink_metadata(&sym).unwrap().is_symlink());
        assert!(fs::symlink_metadata(&dangling).unwrap().is_symlink());
        assert_eq!(hash_of(&image), before);

        // A symlink appearing after staging and before publication is not followed or removed.
        let raced_sym = env.dir.path("raced-sym.p4");
        let e = extract_range_with(&file, &env.parts[3], &raced_sym, || {
            std::os::unix::fs::symlink(&image, &raced_sym).unwrap();
        })
        .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::AlreadyExists);
        assert!(fs::symlink_metadata(&raced_sym).unwrap().is_symlink());
        assert_eq!(
            fs::read_link(&raced_sym).unwrap(),
            image,
            "symlink target stays intact"
        );
        assert_eq!(hash_of(&image), before);
        no_extract_staging(&env);
    }

    fn no_corrupt_leftovers(env: &Env) {
        assert_eq!(
            names(&env.dir)
                .iter()
                .filter(|n| n.contains(".corrupt-"))
                .count(),
            0
        );
    }

    /// Append one committed transaction to the fixture's journal.
    fn append_a_transaction(env: &Env) {
        let data = env.dir.path("tx.bin");
        fs::write(&data, vec![b't'; 4096]).unwrap();
        let script = env.dir.path("tx.script");
        fs::write(
            &script,
            format!("jo -c\njw -b 4000 {}\njc\n", data.display()),
        )
        .unwrap();
        corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap();
    }

    #[test]
    fn a_journal_script_on_a_p4_needing_recovery_is_refused() {
        // debugfs 1.47.4 prints `Journal needs recovery, will not add csums.` on
        // stdout only for this script, exits 0, and applies the `sif`.
        let env = env("corrupt-pending");
        env.build().unwrap();
        append_a_transaction(&env);
        let file = File::open(env.image()).unwrap();
        assert_eq!(
            probe_data(&file, &env.parts[3]).unwrap().state,
            VolumeState::NeedsRecovery
        );
        let before = hash_of(env.image());
        let script = env.dir.path("pending.script");
        fs::write(&script, "jo -c\njc\nsif / uid 1234\n").unwrap();
        let e =
            corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script.clone())).unwrap_err();
        assert!(e.to_string().contains("needs recovery"), "{e}");
        assert_eq!(hash_of(env.image()), before);
        assert!(debugfs("stat /", &extract_p4(&env)).contains("User:     0"));
        no_corrupt_leftovers(&env);
        // Without `jo` the same edit has no journal precondition.
        fs::write(&script, "sif / uid 1234\n").unwrap();
        corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap();
        assert!(debugfs("stat /", &extract_p4(&env)).contains("User:  1234"));
    }

    #[test]
    fn a_journal_script_on_a_journal_that_is_not_empty_is_refused() {
        let env = env("corrupt-log-start");
        env.build().unwrap();
        // A clean volume whose journal superblock still names a log start.
        let at = super::super::install::journal_superblock_offset(&env);
        let mut jsb: [u8; 1024] = peek(env.image(), at, 1024).try_into().unwrap();
        jsb[0x1c..0x20].copy_from_slice(&1_u32.to_be_bytes());
        poke(env.image(), at, &jsb);
        let before = hash_of(env.image());
        let script = env.dir.path("log.script");
        fs::write(&script, "jo\njc\n").unwrap();
        let e = corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap_err();
        assert!(e.to_string().contains("journal is not empty"), "{e}");
        assert_eq!(hash_of(env.image()), before);
        no_corrupt_leftovers(&env);
    }

    #[test]
    fn a_comment_longer_than_the_debugfs_read_chunk_runs_nothing() {
        let env = env("corrupt-long-comment");
        env.build().unwrap();
        // debugfs reads 8,191 bytes at a time: the comment's tail is the sentinel command.
        let text = format!("#{}sif / uid 4321\nstat /\n", "x".repeat(8190));
        // The sentinel does run when debugfs gets the text as written.
        let scratch = env.dir.path("raw.p4");
        fs::copy(extract_p4(&env), &scratch).unwrap();
        let raw = env.dir.path("raw.script");
        fs::write(&raw, &text).unwrap();
        let _ = std::process::Command::new("debugfs")
            .args(["-w", "-f"])
            .arg(&raw)
            .arg(&scratch)
            .output()
            .unwrap();
        assert!(debugfs("stat /", &scratch).contains("User:  4321"));
        // corrupt-for-test runs only the normalized script: `stat /`.
        let before = hash_of(env.image());
        let script = env.dir.path("long.script");
        fs::write(&script, &text).unwrap();
        corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap();
        let stat = debugfs("stat /", &extract_p4(&env));
        assert!(stat.contains("User:     0"), "{stat}");
        assert_eq!(hash_of(env.image()), before, "`stat` changes nothing");
        no_corrupt_leftovers(&env);
    }

    #[test]
    fn a_sif_that_debugfs_silently_ignores_is_caught_after_the_run() {
        // debugfs 1.47.4 prints nothing for `sif <0> uid 9` and changes nothing.
        let env = env("corrupt-ignored");
        env.build().unwrap();
        let before = hash_of(env.image());
        let script = env.dir.path("ignored.script");
        fs::write(&script, "sif / uid 5\nsif <0> uid 9\n").unwrap();
        let e = corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap_err();
        let e = e.to_string();
        assert!(e.contains("<0>") && e.contains("shows no uid"), "{e}");
        assert!(e.contains("nothing was written back"), "{e}");
        assert_eq!(
            hash_of(env.image()),
            before,
            "the valid `sif / uid 5` is not kept"
        );
        no_corrupt_leftovers(&env);
    }

    #[test]
    fn verified_sif_edits_are_kept() {
        let env = env("corrupt-sif");
        env.build().unwrap();
        let script = env.dir.path("sif.script");
        fs::write(
            &script,
            "sif / uid 7\nsif / gid 0xffffffff\nsif / mode 040700\n\
             sif / flags 0x80000\nsif /home links_count 4\nsif / uid 1234\n",
        )
        .unwrap();
        corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap();
        let stat = debugfs("stat /", &extract_p4(&env));
        for want in [
            "User:  1234",
            "Group:    -1",
            "Mode:  0700",
            "Flags: 0x80000",
        ] {
            assert!(stat.contains(want), "{want}: {stat}");
        }
        assert!(debugfs("stat /home", &extract_p4(&env)).contains("Links: 4"));
    }

    #[test]
    fn fsck_check_never_writes() {
        let env = fixture("fsck-check");
        let image = env.image().to_path_buf();
        let tag = Cell::new(0);
        repair_with(&env, &mut RealFs, &tag).unwrap();
        // A second repair crashes after the image rename: a staged link of a dead process remains.
        poke(&image, env.parts[3].offset() + JUNK, &[0xbb; 4096]);
        let e =
            repair_with(&env, &mut Faulty::failing("rename", 2, Kind::Crash), &tag).unwrap_err();
        assert!(
            e.get_ref()
                .and_then(|i| i.downcast_ref::<SimulatedCrash>())
                .is_some()
        );
        age_staging(&image, dead_pid());
        let pre = with(&image, ".pre-fsck");
        let link = fs::read_dir(&env.dir.0)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| base(p).contains(".pre-fsck.new-"))
            .unwrap();
        let before = (
            ino(&image),
            hash_of(&image),
            ino(&pre),
            hash_of(&pre),
            ino(&link),
            hash_of(&link),
        );
        // --check still removes the stale staging of a dead process, but nothing else.
        let listing: Vec<String> = names(&env.dir)
            .into_iter()
            .filter(|n| !n.contains(".fsck-"))
            .collect();
        let modes = std::cell::RefCell::new(Vec::new());
        let mut fake = Faulty::default();
        let out = fsck(&image, RepairMode::Check, repairer(&tag, &modes), &mut fake).unwrap();
        match out {
            RepairOutcome::Checked {
                checker_exit,
                notice,
            } => {
                assert_eq!(checker_exit, 0);
                let notice = notice.unwrap();
                assert!(
                    notice.contains("interrupted sd-fsck publication pending"),
                    "{notice}"
                );
                assert!(notice.contains("just sd-fsck-rollback"), "{notice}");
            }
            other => panic!("{other:?}"),
        }
        assert!(
            fake.ops.is_empty(),
            "--check performs no filesystem operation: {:?}",
            fake.ops
        );
        let after = (
            ino(&image),
            hash_of(&image),
            ino(&pre),
            hash_of(&pre),
            ino(&link),
            hash_of(&link),
        );
        assert_eq!(before, after);
        assert_eq!(
            names(&env.dir),
            listing,
            "no staging file is left by --check"
        );
        // A following rollback still finishes the interrupted publication.
        let out = fsck(
            &image,
            RepairMode::Rollback,
            repairer(&tag, &modes),
            &mut RealFs,
        )
        .unwrap();
        assert_eq!(out, RepairOutcome::RolledBack);
        assert_eq!(
            hash_of(&image),
            before.5,
            "the image from before the interrupted repair is back"
        );
        assert!(!link.exists() && !pre.exists());
    }

    #[test]
    fn repeated_fsck_keeps_the_prior_rollback_until_publication() {
        // Builds: image h0 --repair--> h1 (pre-fsck = h0) --crashed repair--> h2 (link = h1, pre-fsck = h0).
        let build = |name: &str| {
            let env = fixture(name);
            let image = env.image().to_path_buf();
            let h0 = hash_of(&image);
            let tag = Cell::new(0);
            repair_with(&env, &mut RealFs, &tag).unwrap();
            let pre = with(&image, ".pre-fsck");
            assert_eq!(hash_of(&pre), h0);
            poke(&image, env.parts[3].offset() + JUNK, &[0xcc; 4096]);
            let h1b = hash_of(&image);
            // Fails at its link, and at its image rename: nothing changes, the older rollback stays.
            for (op, nth) in [("link", 1), ("rename", 1)] {
                let e = repair_with(&env, &mut Faulty::failing(op, nth, Kind::Error), &tag)
                    .unwrap_err();
                assert!(e.to_string().contains("injected failure"), "{e}");
                assert_eq!(hash_of(&image), h1b, "{op}");
                assert_eq!(hash_of(&pre), h0, "{op}");
                assert!(
                    !names(&env.dir)
                        .iter()
                        .any(|n| n.contains(".new-") || n.contains(".fsck-")),
                    "{op}: {:?}",
                    names(&env.dir)
                );
            }
            // Crash between the two renames.
            repair_with(&env, &mut Faulty::failing("rename", 2, Kind::Crash), &tag).unwrap_err();
            let h2 = hash_of(&image);
            assert_ne!(h2, h1b);
            assert_eq!(
                hash_of(&pre),
                h0,
                "the older rollback is untouched until the new one is complete"
            );
            age_staging(&image, dead_pid());
            (env, image, pre, h1b, h2, tag)
        };
        // The next fsck first renames the staged link over `.pre-fsck`.
        let (env, image, pre, h1b, h2, _tag) = build("fsck-repeat-a");
        let modes = std::cell::RefCell::new(Vec::new());
        let failing = |_: &Path, _: CheckerMode| Ok(8);
        let e = fsck(&image, RepairMode::Repair, failing, &mut RealFs).unwrap_err();
        assert!(e.to_string().contains("--check"), "{e}");
        assert_eq!(
            hash_of(&pre),
            h1b,
            "pre-fsck now holds the image from before the second repair"
        );
        assert_eq!(hash_of(&image), h2);
        assert!(!names(&env.dir).iter().any(|n| n.contains(".new-")));
        // Separately, --rollback finishes it and restores that image.
        let (_env, image, pre, h1b, _h2, tag2) = build("fsck-repeat-b");
        fsck(
            &image,
            RepairMode::Rollback,
            repairer(&tag2, &modes),
            &mut RealFs,
        )
        .unwrap();
        assert_eq!(hash_of(&image), h1b);
        assert!(!pre.exists());
    }

    #[test]
    fn extract_never_destroys_its_source_or_aliases() {
        let env = env("extract-alias");
        env.build().unwrap();
        let image = env.image().to_path_buf();
        let before = hash_of(&image);
        let file = File::open(&image).unwrap();
        // The image itself, a hard link of it, and a symlink to it are all refused.
        let hard = env.dir.path("hard.img");
        fs::hard_link(&image, &hard).unwrap();
        let sym = env.dir.path("sym.img");
        std::os::unix::fs::symlink(&image, &sym).unwrap();
        for out in [&image, &hard, &sym] {
            let e = extract_partition(&file, 4, out).unwrap_err();
            assert!(e.to_string().contains("the image itself"), "{out:?}: {e}");
            assert_eq!(hash_of(&image), before, "{out:?}");
        }
        // A source shorter than the partition fails before the destination is touched.
        let short = env.dir.path("short.img");
        fs::copy(&image, &short).unwrap();
        let cut = File::options().write(true).open(&short).unwrap();
        cut.set_len(env.parts[3].offset() + 4096).unwrap();
        let out = env.dir.path("keep.out");
        fs::write(&out, "precious").unwrap();
        let e = extract_partition(&File::open(&short).unwrap(), 4, &out).unwrap_err();
        assert!(e.to_string().contains("shorter"), "{e}");
        assert_eq!(fs::read(&out).unwrap(), b"precious");
        // Something that is not a regular file is never written.
        assert!(extract_partition(&file, 2, Path::new("/dev/null")).is_err());
        assert!(extract_partition(&file, 2, &env.dir.0).is_err());
        // Staging copies are created exclusively.
        let e = extract_range(&file, &env.parts[3], &out).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::AlreadyExists);
        let e = extract_range(&file, &env.parts[3], &sym).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::AlreadyExists);
        assert_eq!(hash_of(&image), before);
        // The mode is private and the staging directory is cleaned up.
        let fresh = env.dir.path("fresh.out");
        extract_range(&file, &env.parts[3], &fresh).unwrap();
        assert_eq!(
            std::os::unix::fs::MetadataExt::mode(&fs::metadata(&fresh).unwrap()) & 0o777,
            0o600
        );
        assert_eq!(
            names(&env.dir)
                .iter()
                .filter(|n| n.starts_with(".hatos-extract-"))
                .count(),
            0
        );
        let p4 = env.parts[3];
        assert_eq!(
            hash_range(&File::open(&fresh).unwrap(), 0, p4.len()),
            hash_range(&file, p4.offset(), p4.len())
        );
    }

    #[test]
    fn staging_names_that_alias_the_image_cannot_make_fsck_write_it() {
        let env = fixture("fsck-alias");
        let image = env.image().to_path_buf();
        let (ino0, hash0) = (ino(&image), hash_of(&image));
        // A hard link and a symlink planted under this process's own staging names.
        let pid = std::process::id();
        fs::hard_link(&image, with(&image, &format!(".fsck-{pid}.p4"))).unwrap();
        std::os::unix::fs::symlink(&image, with(&image, &format!(".fsck-{pid}"))).unwrap();
        for mode in [RepairMode::Check, RepairMode::Repair] {
            let tag = Cell::new(0);
            let modes = std::cell::RefCell::new(Vec::new());
            // `--check` must not write; a repair may publish a clone, but never writes the old inode.
            let result = fsck(&image, mode, repairer(&tag, &modes), &mut RealFs);
            assert!(result.is_ok(), "{mode:?}: {result:?}");
            if mode == RepairMode::Check {
                assert_eq!((ino(&image), hash_of(&image)), (ino0, hash0.clone()));
            }
            // Re-plant for the next mode.
            let _ = fs::hard_link(&image, with(&image, &format!(".fsck-{pid}.p4")));
        }
        let kept = with(&image, ".pre-fsck");
        assert_eq!(
            (ino(&kept), hash_of(&kept)),
            (ino0, hash0),
            "the old inode is intact"
        );
        assert_eq!(
            fs::metadata(&kept).unwrap().nlink(),
            1,
            "no stray name still aliases it"
        );
    }

    #[test]
    fn pending_publication_is_finished_whatever_its_pid_names() {
        // The pid in `.pre-fsck.new-<pid>` proves nothing: the image lock is the authority.
        // (a) This process's own link, left by a failed call, after the image rename.
        // (b) A link under a live pid (a reused pid, or the test runner's parent).
        for who in ["own", "live"] {
            let env = fixture(&format!("fsck-pid-{who}"));
            let image = env.image().to_path_buf();
            let tag = Cell::new(0);
            let h0 = hash_of(&image);
            let e = repair_with(&env, &mut Faulty::failing("rename", 2, Kind::Crash), &tag)
                .unwrap_err();
            assert!(
                e.get_ref()
                    .and_then(|i| i.downcast_ref::<SimulatedCrash>())
                    .is_some()
            );
            let h1 = hash_of(&image);
            assert_ne!(h1, h0);
            assert!(
                !with(&image, ".pre-fsck").exists(),
                "the crash came before the rollback rename"
            );
            if who == "live" {
                // Rename the staged link and the clone's name to the parent process's pid.
                let live = std::os::unix::process::parent_id();
                let me = std::process::id();
                fs::rename(
                    with(&image, &format!(".pre-fsck.new-{me}")),
                    with(&image, &format!(".pre-fsck.new-{live}")),
                )
                .unwrap();
            }
            // The next run (same process or not) finishes it: `.pre-fsck` is the pre-repair image.
            let modes = std::cell::RefCell::new(Vec::new());
            fsck(
                &image,
                RepairMode::Check,
                repairer(&tag, &modes),
                &mut RealFs,
            )
            .unwrap();
            assert!(
                !with(&image, ".pre-fsck").exists(),
                "{who}: --check never finishes a publication"
            );
            let out = fsck(
                &image,
                RepairMode::Rollback,
                repairer(&tag, &modes),
                &mut RealFs,
            )
            .unwrap();
            assert_eq!(out, RepairOutcome::RolledBack, "{who}");
            assert_eq!(hash_of(&image), h0, "{who}: the pre-repair image is back");
            assert!(
                !names(&env.dir).iter().any(|n| n.contains(".new-")),
                "{who}"
            );
        }
    }

    #[test]
    fn a_build_or_reset_refuses_an_interrupted_repair_publication() {
        // A stop between the image rename and the rollback rename leaves the
        // pre-repair image at `.pre-fsck.new-<pid>`. Rebuilding in place would
        // let the next fsck promote it and a rollback restore it over the build.
        for reset in [false, true] {
            let env = fixture(&format!("fsck-pending-build-{reset}"));
            let image = env.image().to_path_buf();
            let tag = Cell::new(0);
            let h0 = hash_of(&image);
            let e = repair_with(&env, &mut Faulty::failing("rename", 2, Kind::Crash), &tag)
                .unwrap_err();
            assert!(
                e.get_ref()
                    .and_then(|i| i.downcast_ref::<SimulatedCrash>())
                    .is_some()
            );
            let h1 = hash_of(&image);
            let mut args = env.args.clone();
            args.reset = reset;
            let e =
                crate::install::run_build(&args, &env.parts, env.size, 4, &mut |_| {}).unwrap_err();
            assert!(
                e.to_string().contains("interrupted sd-fsck"),
                "{reset}: {e}"
            );
            assert!(e.to_string().contains("sd-fsck-rollback"), "{reset}: {e}");
            assert_eq!(hash_of(&image), h1, "{reset}: the image is untouched");
            assert!(
                names(&env.dir).iter().any(|n| n.contains(".pre-fsck.new-")),
                "{reset}: the retained original is kept"
            );
            // Rolling back finishes the publication; then the build runs.
            let modes = std::cell::RefCell::new(Vec::new());
            let out = fsck(
                &image,
                RepairMode::Rollback,
                repairer(&tag, &modes),
                &mut RealFs,
            )
            .unwrap();
            assert_eq!(out, RepairOutcome::RolledBack, "{reset}");
            assert_eq!(hash_of(&image), h0, "{reset}");
            crate::install::run_build(&args, &env.parts, env.size, 4, &mut |_| {}).unwrap();
        }
    }

    #[test]
    fn a_build_through_an_alias_of_the_image_refuses_a_pending_repair() {
        // The lock follows a symlink and a hard link names the same inode, but
        // the pending link is named after the image's own name: both aliases
        // must still find it (or refuse), never build over it.
        for kind in ["symlink", "hardlink"] {
            let env = fixture(&format!("fsck-pending-alias-{kind}"));
            let image = env.image().to_path_buf();
            let tag = Cell::new(0);
            let _ = repair_with(&env, &mut Faulty::failing("rename", 2, Kind::Crash), &tag)
                .unwrap_err();
            let h1 = hash_of(&image);
            let other = TestDir::new(&format!("fsck-pending-alias-dir-{kind}"));
            let alias = other.path("alias.img");
            if kind == "symlink" {
                std::os::unix::fs::symlink(&image, &alias).unwrap();
            } else {
                fs::hard_link(&image, &alias).unwrap();
            }
            let mut args = env.args.clone();
            args.image = alias.clone();
            let e =
                crate::install::run_build(&args, &env.parts, env.size, 4, &mut |_| {}).unwrap_err();
            assert!(e.to_string().contains("refused"), "{kind}: {e}");
            assert_eq!(hash_of(&image), h1, "{kind}: the image is untouched");
            assert!(
                names(&env.dir).iter().any(|n| n.contains(".pre-fsck.new-")),
                "{kind}: the retained original is kept"
            );
        }
    }

    #[test]
    fn a_hard_linked_image_without_pending_repair_is_refused_by_name() {
        // A second name of the image hides which sidecars belong to it.
        let env = fixture("fsck-hardlink-build");
        let other = TestDir::new("fsck-hardlink-build-dir");
        let alias = other.path("alias.img");
        fs::hard_link(env.image(), &alias).unwrap();
        let mut args = env.args.clone();
        args.image = alias;
        let e = crate::install::run_build(&args, &env.parts, env.size, 4, &mut |_| {}).unwrap_err();
        assert!(e.to_string().contains("2 names"), "{e}");
    }

    #[test]
    fn a_symlinked_image_without_pending_repair_builds() {
        let env = fixture("fsck-symlink-build");
        let other = TestDir::new("fsck-symlink-build-dir");
        let alias = other.path("alias.img");
        std::os::unix::fs::symlink(env.image(), &alias).unwrap();
        let mut args = env.args.clone();
        args.image = alias;
        crate::install::run_build(&args, &env.parts, env.size, 4, &mut |_| {}).unwrap();
    }

    #[test]
    fn names_outside_the_pid_range_are_not_repair_state() {
        // Linux pids are positive and fit a signed 32-bit pid_t.
        for pid in ["0", "2147483648", "4294967295"] {
            let env = fixture(&format!("fsck-pid-range-{pid}"));
            let image = env.image().to_path_buf();
            let h0 = hash_of(&image);
            let odd = with(&image, &format!(".pre-fsck.new-{pid}"));
            fs::write(&odd, "keep").unwrap();
            let staging = with(&image, &format!(".fsck-{pid}"));
            fs::write(&staging, "keep").unwrap();
            let tag = Cell::new(0);
            let modes = std::cell::RefCell::new(Vec::new());
            let _ = fsck(
                &image,
                RepairMode::Rollback,
                repairer(&tag, &modes),
                &mut RealFs,
            );
            assert_eq!(hash_of(&image), h0, "{pid}: the image is untouched");
            assert!(!with(&image, ".pre-fsck").exists(), "{pid}");
            assert_eq!(fs::read(&odd).unwrap(), b"keep", "{pid}");
            assert_eq!(fs::read(&staging).unwrap(), b"keep", "{pid}");
            crate::install::run_build(&env.args, &env.parts, env.size, 4, &mut |_| {})
                .unwrap_or_else(|e| panic!("{pid}: {e}"));
        }
    }

    #[test]
    fn a_pending_link_name_the_tool_never_generates_is_not_promoted() {
        let env = fixture("fsck-pid-spelling");
        let image = env.image().to_path_buf();
        let h0 = hash_of(&image);
        let odd = with(&image, &format!(".pre-fsck.new-0{}", dead_pid()));
        fs::write(&odd, "keep").unwrap();
        let tag = Cell::new(0);
        let modes = std::cell::RefCell::new(Vec::new());
        // Nothing to roll back: the zero-padded name is not a rollback link.
        let _ = fsck(
            &image,
            RepairMode::Rollback,
            repairer(&tag, &modes),
            &mut RealFs,
        );
        assert_eq!(hash_of(&image), h0, "the image is untouched");
        assert!(!with(&image, ".pre-fsck").exists());
        assert_eq!(fs::read(&odd).unwrap(), b"keep");
    }

    #[test]
    fn a_crash_between_link_and_image_rename_leaves_a_link_that_is_dropped() {
        let env = fixture("fsck-link-crash");
        let image = env.image().to_path_buf();
        let (ino0, h0) = (ino(&image), hash_of(&image));
        let tag = Cell::new(0);
        // Crash at the first rename (the image rename): the link exists, the image is untouched.
        let e =
            repair_with(&env, &mut Faulty::failing("rename", 1, Kind::Crash), &tag).unwrap_err();
        assert!(
            e.get_ref()
                .and_then(|i| i.downcast_ref::<SimulatedCrash>())
                .is_some()
        );
        assert_eq!((ino(&image), hash_of(&image)), (ino0, h0.clone()));
        let link = with(&image, &format!(".pre-fsck.new-{}", std::process::id()));
        assert_eq!(ino(&link), ino0, "the staged link names the original inode");
        // The retry (no aging of names) drops the link that names the image's own inode and repairs.
        repair_with(&env, &mut RealFs, &tag).unwrap();
        assert_eq!(hash_of(&with(&image, ".pre-fsck")), h0);
        assert!(!link.exists());
    }

    #[test]
    fn fsck_real_checks_the_tools_before_touching_anything() {
        let env = fixture("fsck-gate");
        let image = env.image().to_path_buf();
        let (ino0, hash0) = (ino(&image), hash_of(&image));
        let listing = names(&env.dir);
        for mode in [RepairMode::Repair, RepairMode::Check] {
            let e = fsck_real_gated(&image, mode, || {
                crate::ext4::check_program_with("e2fsck", || {
                    Ok("e2fsck 1.46.5 (30-Dec-2021)".to_owned())
                })
                .map(|_| ())
            })
            .unwrap_err();
            assert!(e.to_string().contains("1.47"), "{mode:?}: {e}");
            assert_eq!((ino(&image), hash_of(&image)), (ino0, hash0.clone()));
            assert_eq!(
                names(&env.dir),
                listing,
                "no staging file, no lock side effect"
            );
        }
        // A rollback runs no tool, so the gate is not consulted.
        let e = fsck_real_gated(&image, RepairMode::Rollback, || {
            Err(io::Error::other("gate consulted"))
        })
        .unwrap_err();
        assert!(e.to_string().contains("no rollback"), "{e}");
        // The real gate passes on a supported host and a real check runs.
        let out = fsck_real(&image, RepairMode::Check).unwrap();
        assert!(matches!(
            out,
            RepairOutcome::Checked {
                checker_exit: 0,
                ..
            }
        ));
    }

    #[test]
    fn debugfs_script_is_applied_to_p4_only() {
        let env = env("script");
        env.build().unwrap();
        let (x, y) = (4000, 4001);
        for b in [x, y] {
            assert!(
                debugfs(&format!("testb {b}"), &extract(&env)).contains("not in use"),
                "block {b}"
            );
        }
        let a = env.dir.path("a.bin");
        let b = env.dir.path("b.bin");
        fs::write(&a, vec![b'a'; 4096]).unwrap();
        fs::write(&b, vec![b'b'; 4096]).unwrap();
        let script = env.dir.path("journal.script");
        fs::write(
            &script,
            format!(
                "jo -c\njw -b {y} {}\njw -b {x} -r {y} {}\njc\n",
                b.display(),
                a.display()
            ),
        )
        .unwrap();
        let file = File::open(env.image()).unwrap();
        let before_head = hash_range(&file, 0, env.parts[3].offset());
        let tail = env.size - env.parts[3].end();
        let before_tail = hash_range(&file, env.parts[3].end(), tail);
        corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap();
        let after = File::open(env.image()).unwrap();
        assert_eq!(hash_range(&after, 0, env.parts[3].offset()), before_head);
        assert_eq!(hash_range(&after, env.parts[3].end(), tail), before_tail);
        let id = probe_data(&after, &env.parts[3]).unwrap();
        assert_eq!(id.state, VolumeState::NeedsRecovery);
        assert_eq!(id.masks.journal_incompat, 0x11);
        let log = debugfs("logdump", &extract(&env));
        assert_eq!(log.matches("type 2 (commit block)").count(), 2, "{log}");
        assert!(log.contains("revoke"), "{log}");
        // The journaled blocks are not yet in place: the volume ignoring its journal still shows free data.
        assert_eq!(
            p4_bytes(env.image(), env.parts[3].offset() + x * 4096, 4),
            [0; 4]
        );
        assert!(
            crate::probe::check_data_identity(&id, &env.parts[3])
                .unwrap()
                .is_some()
        );
        assert!(
            env.build().is_ok(),
            "an update accepts a pending journal with mask 0x11"
        );
    }

    fn extract(env: &Env) -> PathBuf {
        extract_p4(env)
    }

    fn hash_range(file: &File, off: u64, len: u64) -> String {
        crate::sparse::sha256_range(file, off, len).unwrap()
    }

    /// Every block a `debugfs` edit changes, as (block, new bytes), found by editing a scratch copy of p4.
    fn blocks_changed_by(env: &Env, requests: &[&str]) -> Vec<(u64, Vec<u8>)> {
        let before = extract_p4(env);
        let scratch = env.dir.path("scratch.p4");
        fs::copy(&before, &scratch).unwrap();
        for request in requests {
            let out = std::process::Command::new("debugfs")
                .args(["-w", "-R", request])
                .arg(&scratch)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stderr);
            assert!(
                crate::ext4::debugfs_script_failure(&text).is_none(),
                "{text}"
            );
        }
        let (a, b) = (fs::read(&before).unwrap(), fs::read(&scratch).unwrap());
        a.chunks(4096)
            .zip(b.chunks(4096))
            .enumerate()
            .filter(|(_, (x, y))| x != y)
            .map(|(i, (_, y))| (i as u64, y.to_vec()))
            .collect()
    }

    #[test]
    fn fsck_default_repairs_a_torn_primary_with_an_outstanding_journal() {
        // Real e2fsck 1.47.x. Two block groups, so a backup superblock exists.
        let env = env_with("fsck-torn", 160);
        env.build().unwrap();
        // The committed transaction is a real directory edit: /home/root is renamed
        // (debugfs has no rename: a second name, then the first name removed).
        let changed = blocks_changed_by(&env, &["ln /home/root /home/rooted", "unlink /home/root"]);
        let home = dir_block(&env, "/home");
        assert!(
            changed.iter().any(|(b, _)| *b == home),
            "the edit changes /home's directory block: {:?}",
            changed.iter().map(|(b, _)| b).collect::<Vec<_>>()
        );
        assert!(debugfs("ls /home", &extract_p4(&env)).contains("root"));
        let mut script = String::from("jo -c\n");
        for (block, bytes) in &changed {
            let file = env.dir.path(&format!("tx-{block}.bin"));
            fs::write(&file, bytes).unwrap();
            let _ = writeln!(script, "jw -b {block} {}", file.display());
        }
        script.push_str("jc\n");
        let script_path = env.dir.path("tx.script");
        fs::write(&script_path, script).unwrap();
        corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script_path)).unwrap();
        let log = debugfs("logdump", &extract_p4(&env));
        assert_eq!(log.matches("type 2 (commit block)").count(), 1, "{log}");
        let file = File::open(env.image()).unwrap();
        assert_eq!(
            probe_data(&file, &env.parts[3]).unwrap().state,
            VolumeState::NeedsRecovery
        );
        let listing = debugfs("ls /home", &extract_p4(&env));
        assert!(
            !listing.contains("rooted"),
            "the edit is only in the journal: {listing}"
        );
        corrupt_for_test(env.image(), &CorruptOp::TearSuperblock).unwrap();
        let e = probe_data(&file, &env.parts[3]).unwrap_err();
        assert!(e.to_string().contains("checksum"), "{e}");
        let hash0 = hash_of(env.image());
        // No option: the real repair command.
        let out = fsck_real(env.image(), RepairMode::Repair).unwrap();
        assert!(
            matches!(out, RepairOutcome::Repaired { checker_exit } if checker_exit < 4),
            "{out:?}"
        );
        let repaired = File::open(env.image()).unwrap();
        assert_eq!(
            probe_data(&repaired, &env.parts[3]).unwrap().state,
            VolumeState::Clean
        );
        let plain = extract_p4(&env);
        assert_eq!(real_e2fsck(&plain, CheckerMode::Check).unwrap(), 0);
        let listing = debugfs("ls /home", &plain);
        assert!(
            listing.contains("rooted"),
            "the committed directory change survived the backup-superblock repair: {listing}"
        );
        assert_eq!(hash_of(&with(env.image(), ".pre-fsck")), hash0);
    }

    #[test]
    fn probe_p1_only_reads_generation_with_a_torn_p4() {
        let env = env_with("p1only", 160);
        env.build().unwrap();
        corrupt_for_test(env.image(), &CorruptOp::TearSuperblock).unwrap();
        let file = File::open(env.image()).unwrap();
        let e = probe_data(&file, &env.parts[3]).unwrap_err();
        assert!(e.to_string().contains("checksum"), "{e}");
        assert_eq!(read_generation_of(&file).unwrap(), "gen-0001");
    }

    #[test]
    fn extract_is_bounded_to_the_partition() {
        let env = env("extract");
        env.build().unwrap();
        // Sentinels just outside p2.
        poke(env.image(), env.parts[1].offset() - 1, &[0xee]);
        poke(env.image(), env.parts[1].end(), &[0xee]);
        let out = env.dir.path("p2.out");
        let file = File::open(env.image()).unwrap();
        extract_partition(&file, 2, &out).unwrap();
        let p2 = env.parts[1];
        assert_eq!(fs::metadata(&out).unwrap().len(), p2.len());
        let copy = File::open(&out).unwrap();
        assert_eq!(
            hash_range(&copy, 0, p2.len()),
            hash_range(&file, p2.offset(), p2.len())
        );
        assert_eq!(
            p4_bytes(&out, p2.len() - 1, 1),
            p4_bytes(env.image(), p2.end() - 1, 1)
        );
        assert!(extract_partition(&file, 5, &out).is_err());
        assert!(extract_partition(&file, 0, &out).is_err());
    }
}

mod negative {
    use super::*;

    #[test]
    fn fsck_failure_at_each_step_leaves_the_image_unchanged() {
        for step in 1..=5_u8 {
            for kind in [Kind::Error, Kind::Crash] {
                let env = fixture(&format!("fsck-step{step}-{kind:?}"));
                let image = env.image().to_path_buf();
                let (ino0, hash0) = (ino(&image), hash_of(&image));
                let tag = Cell::new(0);
                let e = repair_with(&env, &mut Faulty::at_step(step, kind), &tag).unwrap_err();
                assert_eq!(
                    e.get_ref()
                        .and_then(|i| i.downcast_ref::<SimulatedCrash>())
                        .is_some(),
                    kind == Kind::Crash,
                    "{e}"
                );
                assert_eq!(
                    (ino(&image), hash_of(&image)),
                    (ino0, hash0.clone()),
                    "step {step} {kind:?}"
                );
                assert!(!with(&image, ".pre-fsck").exists());
                let staged = |env: &Env| {
                    names(&env.dir)
                        .into_iter()
                        .filter(|n| n.contains(".fsck-"))
                        .collect::<Vec<_>>()
                };
                match kind {
                    Kind::Error => assert!(staged(&env).is_empty(), "{:?}", staged(&env)),
                    Kind::Crash if step >= 2 => assert!(
                        !staged(&env).is_empty(),
                        "step {step}: a crash leaves staging"
                    ),
                    Kind::Crash => {}
                }
                // After a crash the process is gone; its staging is removed by the next run.
                age_staging(&image, dead_pid());
                let modes = std::cell::RefCell::new(Vec::new());
                fsck(
                    &image,
                    RepairMode::Check,
                    repairer(&tag, &modes),
                    &mut RealFs,
                )
                .unwrap();
                assert!(
                    staged(&env).is_empty(),
                    "step {step} {kind:?}: {:?}",
                    staged(&env)
                );
                assert_eq!(
                    (ino(&image), hash_of(&image)),
                    (ino0, hash0),
                    "the next run leaves the image alone"
                );
            }
        }
    }

    #[test]
    fn fsck_checker_failure_publishes_nothing() {
        let env = fixture("fsck-exit8");
        let image = env.image().to_path_buf();
        let (ino0, hash0) = (ino(&image), hash_of(&image));
        let e = fsck(&image, RepairMode::Repair, |_, _| Ok(8), &mut RealFs).unwrap_err();
        assert!(
            e.to_string().contains("just sd-fsck --check") && e.to_string().contains("exited 8"),
            "{e}"
        );
        assert_eq!((ino(&image), hash_of(&image)), (ino0, hash0.clone()));
        assert!(!with(&image, ".pre-fsck").exists());
        assert_eq!(
            names(&env.dir)
                .iter()
                .filter(|n| n.contains(".fsck-"))
                .count(),
            0
        );
        // A checker that cannot run is reported and cleaned up the same way.
        let e = fsck(
            &image,
            RepairMode::Repair,
            |_, _| Err(io::Error::other("no e2fsck")),
            &mut RealFs,
        )
        .unwrap_err();
        assert!(e.to_string().contains("no e2fsck"));
        // Verification that still fails stops before publication.
        let calls = Cell::new(0);
        let e = fsck(
            &image,
            RepairMode::Repair,
            |_, mode| {
                calls.set(calls.get() + 1);
                Ok(if mode == CheckerMode::Check { 4 } else { 1 })
            },
            &mut RealFs,
        )
        .unwrap_err();
        assert!(e.to_string().contains("still fails e2fsck -fn"), "{e}");
        assert_eq!(hash_of(&image), hash0);
        // A repair that damages the volume is not published: the clone must probe clean.
        let e = fsck(
            &image,
            RepairMode::Repair,
            |p, mode| {
                if mode == CheckerMode::Repair {
                    poke(p, 1024 + 0x3a, &[0]);
                    poke(p, 1024 + 0x3fc, &[1, 2, 3, 4]);
                }
                Ok(0)
            },
            &mut RealFs,
        )
        .unwrap_err();
        assert!(e.to_string().contains("checksum"), "{e}");
        assert_eq!(hash_of(&image), hash0);
        // An image with no HATOS table, or no file at all, is an error.
        let junk = env.dir.path("junk.img");
        fs::write(&junk, vec![0_u8; 8192]).unwrap();
        assert!(fsck(&junk, RepairMode::Repair, |_, _| Ok(0), &mut RealFs).is_err());
        assert!(
            fsck(
                &env.dir.path("absent.img"),
                RepairMode::Repair,
                |_, _| Ok(0),
                &mut RealFs
            )
            .is_err()
        );
    }

    #[test]
    fn concurrent_fsck_is_refused() {
        let env = fixture("fsck-concurrent");
        let image = env.image().to_path_buf();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let first = {
            let image = image.clone();
            std::thread::spawn(move || {
                fsck(
                    &image,
                    RepairMode::Repair,
                    |_, mode| {
                        if mode == CheckerMode::Repair {
                            started_tx.send(()).unwrap();
                            release_rx.recv().unwrap();
                        }
                        Ok(0)
                    },
                    &mut RealFs,
                )
            })
        };
        started_rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("the first repair reached its checker");
        // HATOS: the competing calls run in a worker, so a lock regression that
        // makes them wait fails the test instead of stalling it.
        let (done_tx, done_rx) = mpsc::channel();
        {
            let image = image.clone();
            std::thread::spawn(move || {
                let results: Vec<_> = [RepairMode::Repair, RepairMode::Check, RepairMode::Rollback]
                    .into_iter()
                    .map(|mode| (mode, fsck(&image, mode, |_, _| Ok(0), &mut RealFs)))
                    .collect();
                let _ = done_tx.send(results);
            });
        }
        let results = done_rx.recv_timeout(std::time::Duration::from_secs(30));
        release_tx.send(()).unwrap();
        let first = first.join().unwrap();
        let results = results.expect("a competing fsck waited instead of returning WouldBlock");
        for (mode, result) in results {
            let e = result.unwrap_err();
            assert_eq!(e.kind(), ErrorKind::WouldBlock, "{mode:?}");
            assert!(
                e.to_string()
                    .contains("in use by a running VM or another hatos-image"),
                "{e}"
            );
        }
        assert!(matches!(first.unwrap(), RepairOutcome::Repaired { .. }));
    }

    #[test]
    fn corrupt_for_test_binds_the_check_to_the_locked_file() {
        let env = env("corrupt-alias");
        env.build().unwrap();
        let before = hash_of(env.image());
        // A second name for a fixture (an in-tree hard link of a shared image looks the same).
        let alias = env.dir.path("alias.img");
        fs::hard_link(env.image(), &alias).unwrap();
        for op in [CorruptOp::ErrorState, CorruptOp::GrowBlocks] {
            let e = corrupt_for_test(&alias, &op).unwrap_err();
            assert!(e.to_string().contains("hard-link"), "{e}");
            let e = corrupt_for_test(env.image(), &op).unwrap_err();
            assert!(e.to_string().contains("hard-link"), "{e}");
        }
        assert_eq!(hash_of(env.image()), before);
        fs::remove_file(&alias).unwrap();
        // A symlink inside the fixtures that leads outside is refused.
        let build_dir = fixtures_parent();
        let stray = build_dir.join(format!("stray-link-{}.img", std::process::id()));
        fs::copy(env.image(), &stray).unwrap();
        let link = env.dir.path("link.img");
        std::os::unix::fs::symlink(&stray, &link).unwrap();
        let stray_hash = hash_of(&stray);
        let e = corrupt_for_test(&link, &CorruptOp::ErrorState).unwrap_err();
        assert!(e.to_string().contains("build/fixtures"), "{e}");
        assert_eq!(hash_of(&stray), stray_hash);
        fs::remove_file(&stray).unwrap();
        // A table that points past the end of the file cannot take an edit.
        let short = env.dir.path("short.img");
        fs::copy(env.image(), &short).unwrap();
        File::options()
            .write(true)
            .open(&short)
            .unwrap()
            .set_len(env.parts[3].offset() + 4096)
            .unwrap();
        let before = hash_of(&short);
        let e = corrupt_for_test(&short, &CorruptOp::ErrorState).unwrap_err();
        assert!(e.to_string().contains("past the end"), "{e}");
        assert_eq!(hash_of(&short), before);
    }

    fn fixtures_parent() -> PathBuf {
        crate::testing::fixtures_dir()
            .parent()
            .unwrap()
            .to_path_buf()
    }

    #[test]
    fn corrupt_for_test_refuses_paths_outside_fixtures() {
        let outside = TestDir::new("outside");
        // `build/` itself is outside `build/fixtures/`.
        let build_dir = outside
            .0
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        assert!(build_dir.ends_with("build"));
        let stray = build_dir.join(format!("stray-{}.img", std::process::id()));
        fs::write(&stray, vec![0_u8; 4096]).unwrap();
        let hash = hash_of(&stray);
        for op in [
            CorruptOp::ErrorState,
            CorruptOp::TearSuperblock,
            CorruptOp::GrowBlocks,
            CorruptOp::DebugfsScript("x".into()),
        ] {
            let e = corrupt_for_test(&stray, &op).unwrap_err();
            assert!(e.to_string().contains("build/fixtures"), "{e}");
        }
        assert_eq!(hash_of(&stray), hash);
        fs::remove_file(&stray).unwrap();
        // Inside the fixtures a table is still required, and a one-group volume has nothing to tear from.
        let env = env("corrupt-small");
        env.build().unwrap();
        let e = corrupt_for_test(env.image(), &CorruptOp::TearSuperblock).unwrap_err();
        assert!(e.to_string().contains("single block group"), "{e}");
        let junk = env.dir.path("junk.img");
        fs::write(&junk, vec![0_u8; 8192]).unwrap();
        assert!(corrupt_for_test(&junk, &CorruptOp::ErrorState).is_err());
        let bad = env.dir.path("bad.script");
        fs::write(&bad, "no_such_command\n").unwrap();
        let before = hash_of(env.image());
        let e = corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(bad)).unwrap_err();
        assert!(e.to_string().contains("not an allowed command"), "{e}");
        // A command that fails while debugfs still exits 0 is an error too, and writes nothing back.
        let silent = env.dir.path("silent.script");
        fs::write(&silent, "sif / uid 0\nsif /no/such/path mode 0100644\n").unwrap();
        let e = corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(silent)).unwrap_err();
        assert!(e.to_string().contains("File not found"), "{e}");
        assert_eq!(
            names(&env.dir)
                .iter()
                .filter(|n| n.contains(".corrupt-"))
                .count(),
            0
        );
        assert_eq!(
            hash_of(env.image()),
            before,
            "a failed script changes nothing"
        );
    }

    fn mk_stage_dir(
        parent: &TestDir,
        kind: ExtractScopeKind,
        scope_name: &OsStr,
        pid: u32,
        suffix: &str,
    ) -> PathBuf {
        let tag = extract_scope_tag(kind, scope_name).unwrap();
        let dir = parent.path(&format!(".hatos-extract-{tag}-{pid}-{suffix}"));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn mk_stage_file(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
        let f = dir.join(name);
        fs::write(&f, data).unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).unwrap();
        f
    }

    #[test]
    fn extract_stage_name_parser_accepts_canonical_and_rejects_legacy_or_malformed() {
        let out_tag = extract_scope_tag(ExtractScopeKind::Output, OsStr::new("work.p4")).unwrap();
        assert_eq!(out_tag.len(), 16);
        assert!(
            out_tag
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        );

        // Domain separation: Output("x.fsck") != Fsck("x") != Corrupt("x") != Output("x").
        let out_x_fsck = extract_scope_tag(ExtractScopeKind::Output, OsStr::new("x.fsck")).unwrap();
        let fsck_x = extract_scope_tag(ExtractScopeKind::Fsck, OsStr::new("x")).unwrap();
        let corrupt_x = extract_scope_tag(ExtractScopeKind::Corrupt, OsStr::new("x")).unwrap();
        let out_x = extract_scope_tag(ExtractScopeKind::Output, OsStr::new("x")).unwrap();
        assert_ne!(out_x_fsck, fsck_x);
        assert_ne!(fsck_x, corrupt_x);
        assert_ne!(out_x, fsck_x);
        assert_ne!(out_x, corrupt_x);

        // Non-UTF-8 basenames hash losslessly and stay distinct.
        let raw_a =
            extract_scope_tag(ExtractScopeKind::Output, OsStr::from_bytes(b"out-\xfe.p4")).unwrap();
        let raw_b =
            extract_scope_tag(ExtractScopeKind::Output, OsStr::from_bytes(b"out-\xff.p4")).unwrap();
        assert_ne!(raw_a, raw_b);
        assert!(extract_scope_tag(ExtractScopeKind::Output, OsStr::new("")).is_none());

        for (candidate, expected) in [
            (format!(".hatos-extract-{out_tag}-1-aB3dE9"), Some(1)),
            (
                format!(".hatos-extract-{out_tag}-2147483647-012345"),
                Some(2_147_483_647),
            ),
            (".hatos-extract-aB12cD".to_owned(), None),
            (format!(".hatos-extract-{out_tag}-0123-AbCdEf"), None),
            (format!(".hatos-extract-{out_tag}-0-AbCdEf"), None),
            (format!(".hatos-extract-{out_tag}-2147483648-AbCdEf"), None),
            (format!(".hatos-extract-{out_tag}-123-AbCdE"), None),
            (format!(".hatos-extract-{out_tag}-123-AbCdEfG"), None),
            (format!(".hatos-extract-{out_tag}-123-AbCd_f"), None),
            (format!(".hatos-extract-{out_tag}-123-AbCdEf.p4"), None),
            (format!(".hatos-extract-{fsck_x}-123-AbCdEf"), None),
            (format!("hatos-extract-{out_tag}-123-AbCdEf"), None),
        ] {
            assert_eq!(
                parse_extract_stage_name(&out_tag, OsStr::new(&candidate)),
                expected,
                "{candidate}"
            );
        }
        assert_eq!(
            parse_extract_stage_name("", OsStr::new(".hatos-extract--123-AbCdEf")),
            None
        );
        assert_eq!(
            parse_extract_stage_name(
                "not-hex-tag-1234",
                OsStr::new(".hatos-extract-not-hex-tag-1234-123-AbCdEf")
            ),
            None
        );
        let mut raw_candidate = format!(".hatos-extract-{out_tag}-123-AbCd").into_bytes();
        raw_candidate.push(0xff);
        assert_eq!(
            parse_extract_stage_name(&out_tag, OsStr::from_bytes(&raw_candidate)),
            None
        );

        for (file_name, valid) in [
            ("extract-AbCd12", true),
            ("extract-012345", true),
            ("extract-AbCd1", false),
            ("extract-AbCd123", false),
            ("extract-AbCd_2", false),
            ("other-AbCd12", false),
        ] {
            assert_eq!(
                parse_extract_stage_file_name(OsStr::new(file_name)),
                valid,
                "{file_name}"
            );
        }
    }

    fn seed_protected_extract_entries(
        env: &Env,
        dead: u32,
        out_name: &OsStr,
    ) -> (Vec<PathBuf>, File, PathBuf, PathBuf) {
        let out_tag = extract_scope_tag(ExtractScopeKind::Output, out_name).unwrap();
        let mut kept = Vec::new();
        for (kind, scope, pid, sfx, fname) in [
            (
                ExtractScopeKind::Output,
                out_name,
                std::os::unix::process::parent_id(),
                "LiVe01",
                "extract-LiVe01",
            ),
            (
                ExtractScopeKind::Output,
                out_name,
                std::process::id(),
                "SeLf01",
                "extract-SeLf01",
            ),
            (
                ExtractScopeKind::Output,
                OsStr::new("other.p4"),
                dead,
                "OtHeR1",
                "extract-OtHeR1",
            ),
            (
                ExtractScopeKind::Fsck,
                out_name,
                dead,
                "DoMaIn",
                "extract-DoMaIn",
            ),
        ] {
            let d = mk_stage_dir(&env.dir, kind, scope, pid, sfx);
            mk_stage_file(&d, fname, b"keep");
            kept.push(d);
        }
        let locked_dir = mk_stage_dir(&env.dir, ExtractScopeKind::Output, out_name, dead, "LoCk01");
        let locked_open = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(mk_stage_file(&locked_dir, "extract-LoCk01", b"locked"))
            .unwrap();
        ofd_lock(&locked_open, libc::F_WRLCK, 0, 0);
        kept.push(locked_dir);

        let legacy = env.dir.path(".hatos-extract-aB12cD");
        fs::create_dir(&legacy).unwrap();
        fs::write(legacy.join("extract-LeG001"), b"legacy").unwrap();
        kept.push(legacy);

        let leading_zero = env
            .dir
            .path(&format!(".hatos-extract-{out_tag}-0{dead}-ZeRo01"));
        fs::create_dir(&leading_zero).unwrap();
        kept.push(leading_zero);

        let real_target = env.dir.path("real-target-dir");
        fs::create_dir(&real_target).unwrap();
        fs::write(real_target.join("keep"), b"keep").unwrap();
        kept.push(real_target.clone());
        for (sfx, target) in [
            ("SyMd01", real_target.clone()),
            ("SyMd02", env.dir.path("no-such")),
        ] {
            let sym = env
                .dir
                .path(&format!(".hatos-extract-{out_tag}-{dead}-{sfx}"));
            std::os::unix::fs::symlink(target, &sym).unwrap();
            kept.push(sym);
        }
        let reg = env
            .dir
            .path(&format!(".hatos-extract-{out_tag}-{dead}-ReG001"));
        fs::write(&reg, b"regular-not-dir").unwrap();
        kept.push(reg);

        let non_priv_dir =
            mk_stage_dir(&env.dir, ExtractScopeKind::Output, out_name, dead, "PuB755");
        mk_stage_file(&non_priv_dir, "extract-PuB755", b"pub");
        fs::set_permissions(&non_priv_dir, fs::Permissions::from_mode(0o755)).unwrap();
        kept.push(non_priv_dir);

        let non_priv_file =
            mk_stage_dir(&env.dir, ExtractScopeKind::Output, out_name, dead, "ChM644");
        let pub_child = mk_stage_file(&non_priv_file, "extract-ChM644", b"pub-child");
        fs::set_permissions(&pub_child, fs::Permissions::from_mode(0o644)).unwrap();
        kept.push(non_priv_file);

        let sub = mk_stage_dir(&env.dir, ExtractScopeKind::Output, out_name, dead, "SuB001");
        fs::create_dir(sub.join("extract-SuB001")).unwrap();
        let sym_in = mk_stage_dir(&env.dir, ExtractScopeKind::Output, out_name, dead, "SyMiN1");
        std::os::unix::fs::symlink(env.image(), sym_in.join("extract-SyMiN1")).unwrap();
        let extra = mk_stage_dir(&env.dir, ExtractScopeKind::Output, out_name, dead, "ExTrA1");
        mk_stage_file(&extra, "extract-ExTrA1", b"1");
        mk_stage_file(&extra, "extract-ExTrA2", b"2");
        let weird = mk_stage_dir(&env.dir, ExtractScopeKind::Output, out_name, dead, "WeIrD1");
        fs::write(weird.join("notes.txt"), b"weird").unwrap();
        kept.extend([sub, sym_in, extra, weird]);

        let hard_other = env.dir.path("precious-alias");
        fs::write(&hard_other, b"precious").unwrap();
        let hard_dir = mk_stage_dir(&env.dir, ExtractScopeKind::Output, out_name, dead, "HaRd01");
        fs::hard_link(&hard_other, hard_dir.join("extract-HaRd01")).unwrap();
        kept.extend([hard_other.clone(), hard_dir]);
        (kept, locked_open, hard_other, real_target)
    }

    #[test]
    fn extract_range_reclaims_stale_stages_and_preserves_protected_entries() {
        let env = fixture("extract-reclaim");
        let dead = dead_pid();
        let out_name = OsStr::new("work.p4");
        let out_tag = extract_scope_tag(ExtractScopeKind::Output, out_name).unwrap();
        let stale_with_file =
            mk_stage_dir(&env.dir, ExtractScopeKind::Output, out_name, dead, "StAlE1");
        mk_stage_file(&stale_with_file, "extract-PaRt01", b"partial");
        let stale_empty =
            mk_stage_dir(&env.dir, ExtractScopeKind::Output, out_name, dead, "EmPtY1");
        let (kept, locked_open, hard_other, real_target) =
            seed_protected_extract_entries(&env, dead, out_name);

        for (uid, alive) in [
            (current_euid().wrapping_add(1), false),
            (current_euid(), true),
        ] {
            reclaim_stale_extract_stages_with(&env.dir.0, &out_tag, None, uid, |_| alive).unwrap();
            assert!(stale_with_file.exists() && stale_empty.exists());
        }

        let image_file = File::open(env.image()).unwrap();
        extract_range(&image_file, &env.parts[3], &env.dir.path("work.p4")).unwrap();
        assert!(!stale_with_file.exists() && !stale_empty.exists());
        for p in &kept {
            assert!(
                fs::symlink_metadata(p).is_ok(),
                "must remain: {}",
                p.display()
            );
        }
        assert_eq!(fs::read(&hard_other).unwrap(), b"precious");
        assert_eq!(fs::metadata(&hard_other).unwrap().nlink(), 2);
        assert_eq!(fs::read(real_target.join("keep")).unwrap(), b"keep");
        drop(locked_open);
    }

    #[test]
    fn reclaim_refuses_when_pid_becomes_alive_after_lock_or_before_rmdir() {
        let dead = dead_pid();
        let out_name = OsStr::new("work.p4");
        let out_tag = extract_scope_tag(ExtractScopeKind::Output, out_name).unwrap();

        let dir_non_empty = TestDir::new("reclaim-pid-race-file");
        let staged_dir = mk_stage_dir(
            &dir_non_empty,
            ExtractScopeKind::Output,
            out_name,
            dead,
            "RaCe01",
        );
        let staged_file = mk_stage_file(&staged_dir, "extract-RaCe01", b"partial");
        let checks = Cell::new(0_usize);
        reclaim_stale_extract_stages_with(&dir_non_empty.0, &out_tag, None, current_euid(), |_| {
            let n = checks.get();
            checks.set(n + 1);
            n > 0
        })
        .unwrap();
        assert_eq!(checks.get(), 2);
        assert!(
            staged_file.exists(),
            "post-lock PID recheck must preserve child"
        );
        assert!(
            staged_dir.exists(),
            "post-lock PID recheck must preserve dir"
        );

        let dir_empty = TestDir::new("reclaim-pid-race-empty");
        let empty_stage = mk_stage_dir(
            &dir_empty,
            ExtractScopeKind::Output,
            out_name,
            dead,
            "RaCe02",
        );
        let empty_checks = Cell::new(0_usize);
        reclaim_stale_extract_stages_with(&dir_empty.0, &out_tag, None, current_euid(), |_| {
            let n = empty_checks.get();
            empty_checks.set(n + 1);
            n > 0
        })
        .unwrap();
        assert_eq!(empty_checks.get(), 2);
        assert!(
            empty_stage.exists(),
            "pre-rmdir PID recheck must preserve empty dir"
        );
    }

    #[test]
    fn extract_range_handles_long_and_non_utf8_output_names() {
        let env = fixture("extract-long-raw");
        let dead = dead_pid();
        let image_file = File::open(env.image()).unwrap();

        let long_name = format!("{}.p4", "a".repeat(235));
        let long_stale = mk_stage_dir(
            &env.dir,
            ExtractScopeKind::Output,
            OsStr::new(&long_name),
            dead,
            "LoNg01",
        );
        mk_stage_file(&long_stale, "extract-LoNg01", b"long");
        let long_out = env.dir.path(&long_name);
        extract_range(&image_file, &env.parts[3], &long_out).unwrap();
        assert!(!long_stale.exists() && long_out.exists());

        let raw_name = OsStr::from_bytes(b"out-\xff-raw.p4");
        let raw_stale = mk_stage_dir(&env.dir, ExtractScopeKind::Output, raw_name, dead, "RaW001");
        mk_stage_file(&raw_stale, "extract-RaW001", b"raw");
        let raw_out = env.dir.0.join(raw_name);
        extract_range(&image_file, &env.parts[3], &raw_out).unwrap();
        assert!(!raw_stale.exists() && raw_out.exists());
    }

    #[test]
    fn fsck_and_corrupt_for_test_reclaim_scoped_orphan_extract_stages() {
        let env = fixture("fsck-corrupt-reclaim");
        let dead = dead_pid();
        let img_name = env.image().file_name().unwrap();

        let fsck_stale = mk_stage_dir(&env.dir, ExtractScopeKind::Fsck, img_name, dead, "FsCk01");
        mk_stage_file(&fsck_stale, "extract-FsCk01", b"fsck-orphan");

        let corrupt_stale = mk_stage_dir(
            &env.dir,
            ExtractScopeKind::Corrupt,
            img_name,
            dead,
            "CoRr01",
        );
        mk_stage_file(&corrupt_stale, "extract-CoRr01", b"corrupt-orphan");

        let out_collision_stale = mk_stage_dir(
            &env.dir,
            ExtractScopeKind::Output,
            OsStr::new(&format!("{}.fsck", img_name.to_string_lossy())),
            dead,
            "OuT001",
        );
        mk_stage_file(&out_collision_stale, "extract-OuT001", b"out-orphan");

        let other_img_fsck_stale = mk_stage_dir(
            &env.dir,
            ExtractScopeKind::Fsck,
            OsStr::new("other.img"),
            dead,
            "OtH001",
        );
        mk_stage_file(&other_img_fsck_stale, "extract-OtH001", b"other-fsck");

        // Real fsck rerun across a synthetic dead prior PID reclaims only its own fsck-scoped dir.
        let mut fake = |_p: &Path, _m: CheckerMode| Ok(0);
        assert!(matches!(
            fsck(env.image(), RepairMode::Check, &mut fake, &mut RealFs).unwrap(),
            RepairOutcome::Checked { .. }
        ));
        assert!(!fsck_stale.exists(), "fsck reclaims its own orphan stage");
        assert!(
            corrupt_stale.exists(),
            "fsck leaves corrupt-for-test orphan stage untouched"
        );
        assert!(
            out_collision_stale.exists(),
            "fsck leaves Output(<image>.fsck) orphan stage untouched"
        );
        assert!(
            other_img_fsck_stale.exists(),
            "fsck leaves other image's fsck orphan stage untouched"
        );

        // corrupt_for_test (DebugfsScript) reclaims its own corrupt-scoped orphan stage.
        let fsck_stale_again =
            mk_stage_dir(&env.dir, ExtractScopeKind::Fsck, img_name, dead, "FsCk02");
        mk_stage_file(&fsck_stale_again, "extract-FsCk02", b"fsck-orphan-2");

        let script = env.dir.path("nop.script");
        fs::write(&script, "sif / uid 0\n").unwrap();
        corrupt_for_test(env.image(), &CorruptOp::DebugfsScript(script)).unwrap();
        assert!(
            !corrupt_stale.exists(),
            "corrupt-for-test reclaims its own orphan stage"
        );
        assert!(
            fsck_stale_again.exists(),
            "corrupt-for-test leaves fsck orphan stage untouched"
        );
    }

    #[test]
    fn extract_range_concurrent_operations_preserve_active_staging_and_no_clobber() {
        let env = fixture("extract-concurrent");
        let out_same = env.dir.path("shared.p4");
        let out_other = env.dir.path("sibling.p4");
        let image_path = env.image().to_path_buf();
        let part = env.parts[3];

        // Barrier pauses both threads after staging + locking, right before publish.
        let barrier = Arc::new(Barrier::new(2));
        let b1 = Arc::clone(&barrier);
        let b2 = Arc::clone(&barrier);
        let img1 = image_path.clone();
        let img2 = image_path.clone();
        let out1 = out_same.clone();
        let out2 = out_same.clone();

        let t1 = std::thread::spawn(move || {
            let f = File::open(img1).unwrap();
            extract_range_with(&f, &part, &out1, || {
                b1.wait();
            })
        });
        let t2 = std::thread::spawn(move || {
            let f = File::open(img2).unwrap();
            extract_range_with(&f, &part, &out2, || {
                b2.wait();
            })
        });

        let r1 = t1.join().unwrap();
        let r2 = t2.join().unwrap();
        match (r1, r2) {
            (Ok(()), Err(e)) | (Err(e), Ok(())) => {
                assert_eq!(e.kind(), ErrorKind::AlreadyExists);
            }
            other => panic!("expected one winner and one AlreadyExists, got {other:?}"),
        }
        assert_eq!(
            crate::sparse::sha256_range(&File::open(&out_same).unwrap(), 0, part.len()).unwrap(),
            crate::sparse::sha256_range(
                &File::open(&image_path).unwrap(),
                part.offset(),
                part.len()
            )
            .unwrap()
        );
        assert_eq!(
            names(&env.dir)
                .iter()
                .filter(|n| n.starts_with(".hatos-extract-"))
                .count(),
            0
        );

        // Concurrent sibling extractions both succeed without interfering.
        let out_a = env.dir.path("sib-a.p4");
        let sib_barrier = Arc::new(Barrier::new(2));
        let sb1 = Arc::clone(&sib_barrier);
        let sb2 = Arc::clone(&sib_barrier);
        let sa = std::thread::spawn({
            let img = image_path.clone();
            let out = out_a.clone();
            move || {
                let f = File::open(img).unwrap();
                extract_range_with(&f, &part, &out, || {
                    sb1.wait();
                })
            }
        });
        let sb = std::thread::spawn({
            let img = image_path.clone();
            let out = out_other.clone();
            move || {
                let f = File::open(img).unwrap();
                extract_range_with(&f, &part, &out, || {
                    sb2.wait();
                })
            }
        });
        sa.join().unwrap().unwrap();
        sb.join().unwrap().unwrap();
        assert!(out_a.exists());
        assert!(out_other.exists());
        assert_eq!(
            names(&env.dir)
                .iter()
                .filter(|n| n.starts_with(".hatos-extract-"))
                .count(),
            0
        );
    }

    fn retired_backups(dir: &Path, image_name: &str) -> Vec<PathBuf> {
        let primary = format!("{image_name}.pre-fsck.retired-");
        let short = crate::repair::retired_short_prefix(OsStr::new(image_name));
        let mut found: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| {
                let e = e.ok()?;
                let name = e.file_name().to_string_lossy().into_owned();
                (name.starts_with(&primary) || name.starts_with(&short)).then_some(e.path())
            })
            .collect();
        found.sort();
        found
    }

    fn repaired_fixture(name: &str) -> (Env, PathBuf, String) {
        let env = fixture(name);
        let image = env.image().to_path_buf();
        let h0 = hash_of(&image);
        let tag = Cell::new(0);
        repair_with(&env, &mut RealFs, &tag).unwrap();
        (env, image, h0)
    }

    fn assert_no_rollback(image: &Path) {
        let tag = Cell::new(0);
        let modes = std::cell::RefCell::new(Vec::new());
        let err = fsck(
            image,
            RepairMode::Rollback,
            repairer(&tag, &modes),
            &mut RealFs,
        )
        .unwrap_err();
        assert!(err.to_string().contains("no rollback"), "{err}");
    }

    fn fake_inputs_for(env: &Env) -> crate::install::Inputs {
        let boot = env.dir.path("fake-boot.img");
        fs::write(&boot, vec![0x11_u8; 4096]).unwrap();
        let root = env.dir.path("fake-root.img");
        fs::write(&root, vec![0x22_u8; 4096]).unwrap();
        let swap = env.dir.path("fake-swap.img");
        fs::write(&swap, vec![0x33_u8; 4096]).unwrap();
        crate::install::Inputs {
            boot_files: env.args.boot_files.clone(),
            boot,
            root,
            swap,
            rootfs_list: env.args.rootfs_list.clone(),
            data_layout: env.args.data_layout.clone(),
            data_label: "hatos-data".to_owned(),
            write_boot_env: false,
        }
    }

    fn fake_data_for(env: &Env) -> impl FnOnce() -> io::Result<PathBuf> + use<> {
        let path = env.dir.path("fake-data.img");
        move || {
            fs::write(&path, vec![0x44_u8; 4096])?;
            Ok(path)
        }
    }

    fn run_ops(
        env: &Env,
        image: &Path,
        reset: bool,
        ops: &mut impl PublishFs,
        before_publish: impl FnOnce(),
    ) -> io::Result<crate::install::Outcome> {
        crate::install::install_with_ops(
            &env.parts,
            image,
            env.size,
            reset,
            &fake_inputs_for(env),
            fake_data_for(env),
            &mut |_| {},
            ops,
            before_publish,
        )
    }

    #[test]
    fn update_and_reset_retire_pre_fsck_even_with_identical_generation() {
        for reset in [false, true] {
            let (env, image, h0) = repaired_fixture(&format!("retire-identical-gen-{reset}"));
            let mut args = env.args.clone();
            args.reset = reset;
            let outcome =
                crate::install::run_build(&args, &env.parts, env.size, 4, &mut |_| {}).unwrap();
            assert_eq!(
                outcome,
                if reset {
                    crate::install::Outcome::Reset
                } else {
                    crate::install::Outcome::Updated
                }
            );
            let h_built = hash_of(&image);
            assert!(!with(&image, ".pre-fsck").exists(), "{reset}");
            let retired = retired_backups(&env.dir.0, &base(&image));
            assert_eq!(retired.len(), 1, "{reset}");
            assert_eq!(hash_of(&retired[0]), h0, "{reset}");
            assert_no_rollback(&image);
            assert_eq!(hash_of(&image), h_built, "{reset}");
        }
    }

    #[test]
    fn fresh_create_retires_abandoned_pre_fsck_and_handles_races() {
        struct LateRaceFs {
            target: PathBuf,
        }
        impl PublishFs for LateRaceFs {
            fn fsync_file(&mut self, file: &File) -> io::Result<()> {
                RealFs.fsync_file(file)
            }
            fn link(&mut self, from: &Path, to: &Path) -> io::Result<()> {
                if to == self.target {
                    fs::write(&self.target, b"late-winner").unwrap();
                }
                RealFs.link(from, to)
            }
            fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
                RealFs.rename(from, to)
            }
            fn unlink(&mut self, path: &Path) -> io::Result<()> {
                RealFs.unlink(path)
            }
            fn fsync_dir(&mut self, dir: &Path) -> io::Result<()> {
                RealFs.fsync_dir(dir)
            }
        }

        // 1. Fresh create over abandoned .pre-fsck retires it.
        let (env1, image1, h0) = repaired_fixture("retire-fresh-abandoned");
        fs::remove_file(&image1).unwrap();
        let outcome =
            crate::install::run_build(&env1.args, &env1.parts, env1.size, 4, &mut |_| {}).unwrap();
        assert_eq!(outcome, crate::install::Outcome::Created);
        assert!(!with(&image1, ".pre-fsck").exists());
        let retired = retired_backups(&env1.dir.0, &base(&image1));
        assert_eq!(retired.len(), 1);
        assert_eq!(hash_of(&retired[0]), h0);
        assert_no_rollback(&image1);

        // 2. Racing target before retire_pre_fsck & dangling symlink: fail AlreadyExists immediately, keep .pre-fsck.
        for kind in ["racer", "dangling"] {
            let (env, image, h0_k) = repaired_fixture(&format!("retire-fresh-{kind}"));
            fs::remove_file(&image).unwrap();
            if kind == "dangling" {
                std::os::unix::fs::symlink(env.dir.path("missing"), &image).unwrap();
            }
            let mut rec = Faulty::default();
            let err = run_ops(&env, &image, false, &mut rec, || {
                if kind == "racer" {
                    fs::write(&image, b"racer").unwrap();
                }
            })
            .unwrap_err();
            assert_eq!(err.kind(), ErrorKind::AlreadyExists, "{kind}");
            assert!(rec.ops.is_empty(), "{kind}: {:?}", rec.ops);
            assert_eq!(hash_of(&with(&image, ".pre-fsck")), h0_k, "{kind}");
            assert_eq!(
                retired_backups(&env.dir.0, &base(&image)),
                Vec::<PathBuf>::new()
            );
        }

        // 3. Locked abandoned .pre-fsck refuses WouldBlock.
        let (env4, image4, h0_4) = repaired_fixture("retire-fresh-locked");
        fs::remove_file(&image4).unwrap();
        let _guard = crate::lock::lock_image(&with(&image4, ".pre-fsck")).unwrap();
        let err = crate::install::run_build(&env4.args, &env4.parts, env4.size, 4, &mut |_| {})
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::WouldBlock);
        assert_eq!(hash_of(&with(&image4, ".pre-fsck")), h0_4);
        assert!(!image4.exists());

        // 4. Late race in PublishFs::link: competing image & retired backup both preserved.
        let (env5, image5, h0_5) = repaired_fixture("retire-fresh-late-race");
        fs::remove_file(&image5).unwrap();
        let mut late_fs = LateRaceFs {
            target: fs::canonicalize(&env5.dir.0).unwrap().join(base(&image5)),
        };
        let err = run_ops(&env5, &image5, false, &mut late_fs, || {}).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&image5).unwrap(), b"late-winner");
        assert!(!with(&image5, ".pre-fsck").exists());
        let retired5 = retired_backups(&env5.dir.0, &base(&image5));
        assert_eq!(retired5.len(), 1);
        assert_eq!(hash_of(&retired5[0]), h0_5);
        assert!(
            !names(&env5.dir).iter().any(|n| n.contains(".new-")),
            "private staging file removed"
        );
    }

    #[test]
    fn fresh_create_refuses_midbuild_parent_symlink_retarget() {
        let (env_p, image_p, h0_p) = repaired_fixture("retire-fresh-parent-retarget");
        fs::remove_file(&image_p).unwrap();
        let other_dir = TestDir::new("retire-fresh-parent-retarget-other");
        let holder = TestDir::new("retire-fresh-parent-retarget-holder");
        let dir_link = holder.path("dir-link");
        std::os::unix::fs::symlink(&env_p.dir.0, &dir_link).unwrap();
        let target_via_link = dir_link.join(base(&image_p));
        let mut rec_p = Faulty::default();
        let err = run_ops(&env_p, &target_via_link, false, &mut rec_p, || {
            fs::remove_file(&dir_link).unwrap();
            std::os::unix::fs::symlink(&other_dir.0, &dir_link).unwrap();
        })
        .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Other);
        assert!(
            err.to_string().contains("parent directory changed"),
            "{err}"
        );
        assert!(rec_p.ops.is_empty(), "{:?}", rec_p.ops);
        assert_eq!(hash_of(&with(&image_p, ".pre-fsck")), h0_p);
        assert!(!image_p.exists());
        assert!(!other_dir.path(&base(&image_p)).exists());
        assert!(
            !names(&env_p.dir).iter().any(|n| n.contains(".new-")),
            "canonical private staging file cleaned up after parent retarget"
        );
    }

    #[test]
    fn fresh_create_late_parent_retarget_publishes_to_pinned_canonical_dir() {
        struct LateRetargetFs {
            dir_link: PathBuf,
            other_dir: PathBuf,
            retargeted: bool,
        }
        impl PublishFs for LateRetargetFs {
            fn fsync_file(&mut self, file: &File) -> io::Result<()> {
                RealFs.fsync_file(file)
            }
            fn link(&mut self, from: &Path, to: &Path) -> io::Result<()> {
                if !self.retargeted {
                    self.retargeted = true;
                    fs::remove_file(&self.dir_link).unwrap();
                    std::os::unix::fs::symlink(&self.other_dir, &self.dir_link).unwrap();
                }
                RealFs.link(from, to)
            }
            fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
                RealFs.rename(from, to)
            }
            fn unlink(&mut self, path: &Path) -> io::Result<()> {
                RealFs.unlink(path)
            }
            fn fsync_dir(&mut self, dir: &Path) -> io::Result<()> {
                RealFs.fsync_dir(dir)
            }
        }

        let (env, image, h0) = repaired_fixture("retire-fresh-late-retarget");
        fs::remove_file(&image).unwrap();
        let other_dir = TestDir::new("retire-fresh-late-retarget-other");
        let holder = TestDir::new("retire-fresh-late-retarget-holder");
        let dir_link = holder.path("dir-link");
        std::os::unix::fs::symlink(&env.dir.0, &dir_link).unwrap();
        let target_via_link = dir_link.join(base(&image));

        let mut fs_ops = LateRetargetFs {
            dir_link,
            other_dir: other_dir.0.clone(),
            retargeted: false,
        };
        let outcome = run_ops(&env, &target_via_link, false, &mut fs_ops, || {}).unwrap();
        assert_eq!(outcome, crate::install::Outcome::Created);
        assert!(fs_ops.retargeted);
        assert!(image.exists(), "published to pinned canonical dir");
        assert!(!with(&image, ".pre-fsck").exists());
        let retired = retired_backups(&env.dir.0, &base(&image));
        assert_eq!(retired.len(), 1);
        assert_eq!(hash_of(&retired[0]), h0);
        assert!(!names(&env.dir).iter().any(|n| n.contains(".new-")));
        assert!(names(&other_dir).is_empty(), "{:?}", names(&other_dir));
        assert_no_rollback(&image);
    }

    #[test]
    fn open_locked_with_pins_canonical_public_and_private_parent() {
        let dir1 = TestDir::new("open-locked-pin-1");
        let dir2 = TestDir::new("open-locked-pin-2");
        let holder = TestDir::new("open-locked-pin-holder");
        let dir_link = holder.path("dir-link");
        std::os::unix::fs::symlink(&dir1.0, &dir_link).unwrap();
        let canonical_dir1 = fs::canonicalize(&dir1.0).unwrap();
        let target_via_link = dir_link.join("hatos-sd.img");

        let (lock, publish_to) = crate::install::open_locked_with(&target_via_link, || {
            fs::remove_file(&dir_link).unwrap();
            std::os::unix::fs::symlink(&dir2.0, &dir_link).unwrap();
        })
        .unwrap();
        assert_eq!(publish_to, Some(canonical_dir1.join("hatos-sd.img")));
        assert_eq!(lock.path().parent(), Some(canonical_dir1.as_path()));
        lock.unlink_if_still_named().unwrap();
    }

    #[test]
    fn symlink_alias_build_retires_canonical_pre_fsck() {
        for reset in [false, true] {
            let (env, image, h0) = repaired_fixture(&format!("retire-symlink-alias-{reset}"));
            let other = TestDir::new(&format!("retire-symlink-alias-dir-{reset}"));
            let alias = other.path("alias.img");
            std::os::unix::fs::symlink(&image, &alias).unwrap();

            let mut args = env.args.clone();
            args.image = alias;
            args.reset = reset;
            crate::install::run_build(&args, &env.parts, env.size, 4, &mut |_| {}).unwrap();

            assert!(!with(&image, ".pre-fsck").exists());
            let retired = retired_backups(&env.dir.0, &base(&image));
            assert_eq!(retired.len(), 1);
            assert_eq!(hash_of(&retired[0]), h0);
            assert!(!names(&other).iter().any(|n| n.contains(".pre-fsck")));
            assert_no_rollback(&image);
        }

        let (env, image, h0) = repaired_fixture("retire-parent-symlink-create");
        fs::remove_file(&image).unwrap();
        let link_parent = TestDir::new("retire-parent-symlink-holder");
        let dir_link = link_parent.path("dir-link");
        std::os::unix::fs::symlink(&env.dir.0, &dir_link).unwrap();
        let mut args = env.args.clone();
        args.image = dir_link.join(base(&image));
        let outcome =
            crate::install::run_build(&args, &env.parts, env.size, 4, &mut |_| {}).unwrap();
        assert_eq!(outcome, crate::install::Outcome::Created);
        let retired = retired_backups(&env.dir.0, &base(&image));
        assert_eq!(retired.len(), 1);
        assert_eq!(hash_of(&retired[0]), h0);
    }

    #[test]
    fn failed_preflight_or_staged_prep_preserves_pre_fsck() {
        let (env, image, h0) = repaired_fixture("retire-preflight-fail");
        let h1 = hash_of(&image);
        let pre = with(&image, ".pre-fsck");

        let mut bad_args = env.args.clone();
        bad_args.boot_files.retain(|(name, _)| name != "generation");
        assert!(
            crate::install::run_build(&bad_args, &env.parts, env.size, 4, &mut |_| {}).is_err()
        );
        assert_eq!(hash_of(&image), h1);

        assert!(
            crate::install::install_with(
                &env.parts,
                &image,
                env.size + 4096,
                false,
                &fake_inputs_for(&env),
                fake_data_for(&env),
                &mut |_| {},
            )
            .is_err()
        );

        assert!(
            crate::install::install_with(
                &env.parts,
                &image,
                env.size,
                true,
                &fake_inputs_for(&env),
                || Err(io::Error::other("make_data failed")),
                &mut |_| {},
            )
            .is_err()
        );

        corrupt_for_test(&image, &CorruptOp::GrowBlocks).unwrap();
        assert!(
            crate::install::run_build(&env.args, &env.parts, env.size, 4, &mut |_| {}).is_err()
        );

        assert!(pre.exists());
        assert_eq!(
            retired_backups(&env.dir.0, &base(&image)),
            Vec::<PathBuf>::new()
        );
        let tag = Cell::new(0);
        let modes = std::cell::RefCell::new(Vec::new());
        let out = fsck(
            &image,
            RepairMode::Rollback,
            repairer(&tag, &modes),
            &mut RealFs,
        )
        .unwrap();
        assert_eq!(out, RepairOutcome::RolledBack);
        assert_eq!(hash_of(&image), h0);
    }

    #[test]
    fn retire_pre_fsck_and_rollback_safety_and_no_clobber() {
        struct RetryOnceFs {
            sentinel: Option<PathBuf>,
        }
        impl PublishFs for RetryOnceFs {
            fn fsync_file(&mut self, file: &File) -> io::Result<()> {
                RealFs.fsync_file(file)
            }
            fn link(&mut self, from: &Path, to: &Path) -> io::Result<()> {
                RealFs.link(from, to)
            }
            fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
                RealFs.rename(from, to)
            }
            fn rename_noreplace(&mut self, from: &Path, to: &Path) -> io::Result<()> {
                if self.sentinel.is_none() {
                    fs::write(to, b"sentinel").unwrap();
                    self.sentinel = Some(to.to_path_buf());
                }
                RealFs.rename_noreplace(from, to)
            }
            fn unlink(&mut self, path: &Path) -> io::Result<()> {
                RealFs.unlink(path)
            }
            fn fsync_dir(&mut self, dir: &Path) -> io::Result<()> {
                RealFs.fsync_dir(dir)
            }
        }

        // 1. Pre-existing retired file and unrelated file preserved; real RENAME_NOREPLACE EEXIST retries.
        let (env, image, h0) = repaired_fixture("retire-no-clobber");
        let unrelated = env.dir.path("unrelated.txt");
        let existing_retired = with(&image, ".pre-fsck.retired-1-000000");
        fs::write(&unrelated, b"keep-me").unwrap();
        fs::write(&existing_retired, b"old-retired").unwrap();

        let mut retry_fs = RetryOnceFs { sentinel: None };
        run_ops(&env, &image, false, &mut retry_fs, || {}).unwrap();
        let sentinel = retry_fs
            .sentinel
            .expect("sentinel created on first candidate");
        assert_eq!(fs::read(&sentinel).unwrap(), b"sentinel");
        assert_eq!(fs::read(&unrelated).unwrap(), b"keep-me");
        assert_eq!(fs::read(&existing_retired).unwrap(), b"old-retired");
        let retired = retired_backups(&env.dir.0, &base(&image));
        assert_eq!(retired.len(), 3);
        assert!(retired.iter().any(|p| hash_of(p) == h0));

        // 2. Non-regular .pre-fsck (symlink, dir) refused by BOTH build and rollback; hardlink alias refused too.
        let tag = Cell::new(0);
        let modes = std::cell::RefCell::new(Vec::new());
        for kind in ["symlink", "dir", "hardlink"] {
            let env_nr = fixture(&format!("retire-nonreg-{kind}"));
            let img_nr = env_nr.image().to_path_buf();
            let h_nr = hash_of(&img_nr);
            let pre_nr = with(&img_nr, ".pre-fsck");
            let sym_target = env_nr.dir.path("sym-target");
            fs::write(&sym_target, b"untouched").unwrap();
            match kind {
                "symlink" => std::os::unix::fs::symlink(&sym_target, &pre_nr).unwrap(),
                "dir" => fs::create_dir(&pre_nr).unwrap(),
                "hardlink" => fs::hard_link(&img_nr, &pre_nr).unwrap(),
                _ => unreachable!(),
            }
            let e_build =
                crate::install::run_build(&env_nr.args, &env_nr.parts, env_nr.size, 4, &mut |_| {})
                    .unwrap_err();
            let e_rb = fsck(
                &img_nr,
                RepairMode::Rollback,
                repairer(&tag, &modes),
                &mut RealFs,
            )
            .unwrap_err();
            if kind == "hardlink" {
                assert!(e_build.to_string().contains("2 names"), "{e_build}");
                assert!(e_rb.to_string().contains("aliases the image"), "{e_rb}");
            } else {
                assert!(
                    e_build.to_string().contains("not a regular file"),
                    "{e_build}"
                );
                assert!(e_rb.to_string().contains("not a regular file"), "{e_rb}");
            }
            assert_eq!(hash_of(&img_nr), h_nr);
            assert_eq!(fs::read(&sym_target).unwrap(), b"untouched");
        }

        // 3. Locked .pre-fsck is refused with WouldBlock without touching image.
        let (env_lk, img_lk, _) = repaired_fixture("retire-locked-pre");
        let h_lk = hash_of(&img_lk);
        let pre_lk = with(&img_lk, ".pre-fsck");
        let _guard = crate::lock::lock_image(&pre_lk).unwrap();
        let err =
            crate::install::run_build(&env_lk.args, &env_lk.parts, env_lk.size, 4, &mut |_| {})
                .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::WouldBlock);
        assert_eq!(hash_of(&img_lk), h_lk);
        assert!(pre_lk.exists());
    }

    #[test]
    fn retire_pre_fsck_allows_readonly_on_build_and_reset_while_rollback_refuses() {
        if current_euid() == 0 {
            return;
        }
        // 1. Rollback still refuses a mode-0444 .pre-fsck without mutating image or backup.
        let (_env_rb, img_rb, orig_rb) = repaired_fixture("retire-ro-rb");
        let built_rb = hash_of(&img_rb);
        let pre_rb = with(&img_rb, ".pre-fsck");
        fs::set_permissions(&pre_rb, fs::Permissions::from_mode(0o444)).unwrap();
        let tag = Cell::new(0);
        let modes = std::cell::RefCell::new(Vec::new());
        let e_rb = fsck(
            &img_rb,
            RepairMode::Rollback,
            repairer(&tag, &modes),
            &mut RealFs,
        )
        .unwrap_err();
        assert_eq!(e_rb.kind(), ErrorKind::PermissionDenied, "{e_rb}");
        assert!(e_rb.to_string().contains(".pre-fsck"), "{e_rb}");
        assert_eq!(
            fs::symlink_metadata(&pre_rb).unwrap().permissions().mode() & 0o777,
            0o444
        );
        assert_eq!(hash_of(&img_rb), built_rb);
        assert_eq!(hash_of(&pre_rb), orig_rb);

        // 2. Update, --reset, and fresh create all retire a real mode-0444 .pre-fsck
        //    in fsync_file -> rename_noreplace -> fsync_dir order, preserving mode and bytes.
        for (label, reset, delete_first) in [
            ("update", false, false),
            ("reset", true, false),
            ("create", false, true),
        ] {
            let (env, image, orig_hash) = repaired_fixture(&format!("retire-ro-{label}"));
            let pre = with(&image, ".pre-fsck");
            fs::set_permissions(&pre, fs::Permissions::from_mode(0o444)).unwrap();
            if delete_first {
                fs::remove_file(&image).unwrap();
            }
            let mut rec = Faulty::default();
            run_ops(&env, &image, reset, &mut rec, || {}).unwrap();
            assert_eq!(rec.ops[0], "fsync_file(clone)", "{label}: {:?}", rec.ops);
            assert!(
                rec.ops[1].starts_with("rename_noreplace("),
                "{label}: {:?}",
                rec.ops
            );
            assert_eq!(rec.ops[2], "fsync_dir", "{label}: {:?}", rec.ops);
            assert!(!pre.exists());
            let retired = retired_backups(&env.dir.0, &base(&image));
            assert_eq!(retired.len(), 1, "{label}: {retired:?}");
            assert_eq!(
                fs::symlink_metadata(&retired[0])
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o444
            );
            assert_eq!(hash_of(&retired[0]), orig_hash);
            assert_no_rollback(&image);
        }

        // 3. Unreadable mode-0000 .pre-fsck is still refused with PermissionDenied.
        let (env_0000, img_0000, orig_0000) = repaired_fixture("retire-ro-0000");
        let built_0000 = hash_of(&img_0000);
        let pre_0000 = with(&img_0000, ".pre-fsck");
        fs::set_permissions(&pre_0000, fs::Permissions::from_mode(0o000)).unwrap();
        let e_0000 = crate::install::run_build(
            &env_0000.args,
            &env_0000.parts,
            env_0000.size,
            4,
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(e_0000.kind(), ErrorKind::PermissionDenied, "{e_0000}");
        assert!(e_0000.to_string().contains(".pre-fsck"), "{e_0000}");
        assert_eq!(
            fs::symlink_metadata(&pre_0000)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o000
        );
        fs::set_permissions(&pre_0000, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(hash_of(&img_0000), built_0000);
        assert_eq!(hash_of(&pre_0000), orig_0000);
    }

    #[test]
    fn retire_pre_fsck_readonly_contention_and_serialization() {
        if current_euid() == 0 {
            return;
        }
        // 1. Existing exclusive F_WRLCK writer/rollback blocks read-only retirement.
        let (env_w, img_w, orig_w) = repaired_fixture("retire-ro-writer-lk");
        let built_w = hash_of(&img_w);
        let pre_w = with(&img_w, ".pre-fsck");
        let writer_guard = crate::lock::lock_image(&pre_w).unwrap();
        fs::set_permissions(&pre_w, fs::Permissions::from_mode(0o444)).unwrap();
        let err_w =
            crate::install::run_build(&env_w.args, &env_w.parts, env_w.size, 4, &mut |_| {})
                .unwrap_err();
        assert_eq!(err_w.kind(), ErrorKind::WouldBlock, "{err_w}");
        assert_eq!(hash_of(&img_w), built_w);
        assert_eq!(hash_of(&pre_w), orig_w);
        assert_eq!(
            fs::symlink_metadata(&pre_w).unwrap().permissions().mode() & 0o777,
            0o444
        );
        drop(writer_guard);

        // 2. Held read-only retiree lock blocks F_WRLCK writers and serializes competing retirees.
        let (env_c, img_c, orig_c) = repaired_fixture("retire-ro-compete");
        let pre_c = with(&img_c, ".pre-fsck");
        let rw_probe = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pre_c)
            .unwrap();
        fs::set_permissions(&pre_c, fs::Permissions::from_mode(0o444)).unwrap();
        let img_lock = crate::lock::lock_image(&img_c).unwrap();
        let ro_guard = open_and_lock_pre_fsck(&img_c, &pre_c, &img_lock, PreFsckLockMode::Retire)
            .unwrap()
            .expect("read-only .pre-fsck lock");
        assert!(
            !crate::lock::try_lock(&rw_probe).unwrap(),
            "read-only retiree F_RDLCK must block F_WRLCK"
        );
        let err_peer_lock =
            open_and_lock_pre_fsck(&img_c, &pre_c, &img_lock, PreFsckLockMode::Retire).unwrap_err();
        assert_eq!(
            err_peer_lock.kind(),
            ErrorKind::WouldBlock,
            "{err_peer_lock}"
        );
        drop(img_lock);

        fs::remove_file(&img_c).unwrap();
        let err_peer_build =
            crate::install::run_build(&env_c.args, &env_c.parts, env_c.size, 4, &mut |_| {})
                .unwrap_err();
        assert_eq!(
            err_peer_build.kind(),
            ErrorKind::WouldBlock,
            "{err_peer_build}"
        );
        assert!(!img_c.exists());
        assert!(pre_c.exists());
        assert_eq!(
            fs::symlink_metadata(&pre_c).unwrap().permissions().mode() & 0o777,
            0o444
        );
        assert_eq!(hash_of(&pre_c), orig_c);
        drop(ro_guard);
    }

    #[test]
    fn retire_pre_fsck_readonly_crash_and_refusal_recovery() {
        if current_euid() == 0 {
            return;
        }
        // 1. Failure at fsync_file before rename_noreplace: image and 0444 .pre-fsck untouched.
        let (env_0, img_0, h0_0) = repaired_fixture("retire-ro-fail-fsync");
        let h1_0 = hash_of(&img_0);
        let pre_0 = with(&img_0, ".pre-fsck");
        fs::set_permissions(&pre_0, fs::Permissions::from_mode(0o444)).unwrap();
        let mut fail_fsync_file = Faulty::failing("fsync_file", 1, Kind::Error);
        assert!(run_ops(&env_0, &img_0, false, &mut fail_fsync_file, || {}).is_err());
        assert_eq!(hash_of(&img_0), h1_0);
        assert_eq!(hash_of(&pre_0), h0_0);
        assert_eq!(
            fs::symlink_metadata(&pre_0).unwrap().permissions().mode() & 0o777,
            0o444
        );
        assert_eq!(
            retired_backups(&env_0.dir.0, &base(&img_0)),
            Vec::<PathBuf>::new()
        );

        // 2. Crash at rename_noreplace: image and 0444 .pre-fsck untouched; retry retires cleanly.
        let (env_1, img_1, h0_1) = repaired_fixture("retire-ro-crash-rename");
        let h1_1 = hash_of(&img_1);
        let pre_1 = with(&img_1, ".pre-fsck");
        fs::set_permissions(&pre_1, fs::Permissions::from_mode(0o444)).unwrap();
        let mut crash_rename = Faulty::failing("rename_noreplace", 1, Kind::Crash);
        let err_1 = run_ops(&env_1, &img_1, false, &mut crash_rename, || {}).unwrap_err();
        assert!(crate::repair::is_crash(&err_1));
        assert_eq!(hash_of(&img_1), h1_1);
        assert_eq!(hash_of(&pre_1), h0_1);
        assert_eq!(
            fs::symlink_metadata(&pre_1).unwrap().permissions().mode() & 0o777,
            0o444
        );
        crate::install::run_build(&env_1.args, &env_1.parts, env_1.size, 4, &mut |_| {}).unwrap();
        assert!(!pre_1.exists());
        let retired_1 = retired_backups(&env_1.dir.0, &base(&img_1));
        assert_eq!(retired_1.len(), 1);
        assert_eq!(hash_of(&retired_1[0]), h0_1);
        assert_eq!(
            fs::symlink_metadata(&retired_1[0])
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o444
        );

        // 3. Crash at fsync_dir after rename_noreplace: 0444 backup retired, ENOENT retry syncs dir.
        let (env_2, img_2, h0_2) = repaired_fixture("retire-ro-crash-fsync-dir");
        let h1_2 = hash_of(&img_2);
        let pre_2 = with(&img_2, ".pre-fsck");
        fs::set_permissions(&pre_2, fs::Permissions::from_mode(0o444)).unwrap();
        let mut crash_dir = Faulty::failing("fsync_dir", 1, Kind::Crash);
        let err_2 = run_ops(&env_2, &img_2, false, &mut crash_dir, || {}).unwrap_err();
        assert!(crate::repair::is_crash(&err_2));
        assert_eq!(hash_of(&img_2), h1_2);
        assert!(!pre_2.exists());
        let retired_2 = retired_backups(&env_2.dir.0, &base(&img_2));
        assert_eq!(retired_2.len(), 1);
        assert_eq!(hash_of(&retired_2[0]), h0_2);
        assert_eq!(
            fs::symlink_metadata(&retired_2[0])
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o444
        );
        assert_no_rollback(&img_2);

        let mut rec_retry = Faulty::default();
        run_ops(&env_2, &img_2, false, &mut rec_retry, || {}).unwrap();
        assert_eq!(rec_retry.ops, vec!["fsync_dir"]);
    }

    #[test]
    fn retire_pre_fsck_ordering() {
        for (label, reset, delete_first) in [
            ("update", false, false),
            ("reset", true, false),
            ("create", false, true),
        ] {
            let (env, image, _) = repaired_fixture(&format!("retire-order-{label}"));
            if delete_first {
                fs::remove_file(&image).unwrap();
            }
            let mut rec = Faulty::default();
            run_ops(&env, &image, reset, &mut rec, || {}).unwrap();
            assert_eq!(rec.ops[0], "fsync_file(clone)", "{label}: {:?}", rec.ops);
            assert!(
                rec.ops[1].starts_with("rename_noreplace("),
                "{label}: {:?}",
                rec.ops
            );
            assert_eq!(rec.ops[2], "fsync_dir", "{label}: {:?}", rec.ops);
            if delete_first {
                assert!(rec.ops[3].starts_with("link("), "{label}: {:?}", rec.ops);
                assert!(rec.ops[4].starts_with("unlink("), "{label}: {:?}", rec.ops);
                assert_eq!(rec.ops[5], "fsync_dir", "{label}: {:?}", rec.ops);
            } else {
                assert_eq!(rec.ops.len(), 3, "{label}: {:?}", rec.ops);
            }
        }
    }

    #[test]
    fn retire_pre_fsck_crash_durability_and_enoent_retry() {
        // 0. Failure at fsync_file before rename_noreplace: image and .pre-fsck untouched.
        let (env_c0, img_c0, h0_c0) = repaired_fixture("retire-fail-fsync-file");
        let h1_c0 = hash_of(&img_c0);
        let mut fail_fsync_file = Faulty::failing("fsync_file", 1, Kind::Error);
        assert!(run_ops(&env_c0, &img_c0, false, &mut fail_fsync_file, || {}).is_err());
        assert_eq!(hash_of(&img_c0), h1_c0);
        assert_eq!(hash_of(&with(&img_c0, ".pre-fsck")), h0_c0);
        assert_eq!(
            retired_backups(&env_c0.dir.0, &base(&img_c0)),
            Vec::<PathBuf>::new()
        );
        // 1. Crash at rename_noreplace: image and .pre-fsck untouched; retry succeeds.
        let (env_c1, img_c1, h0_c1) = repaired_fixture("retire-crash-rename");
        let h1_c1 = hash_of(&img_c1);
        let mut crash_rename = Faulty::failing("rename_noreplace", 1, Kind::Crash);
        let err = run_ops(&env_c1, &img_c1, false, &mut crash_rename, || {}).unwrap_err();
        assert!(crate::repair::is_crash(&err));
        assert_eq!(hash_of(&img_c1), h1_c1);
        assert_eq!(hash_of(&with(&img_c1, ".pre-fsck")), h0_c1);
        assert_eq!(
            retired_backups(&env_c1.dir.0, &base(&img_c1)),
            Vec::<PathBuf>::new()
        );
        crate::install::run_build(&env_c1.args, &env_c1.parts, env_c1.size, 4, &mut |_| {})
            .unwrap();
        assert!(!with(&img_c1, ".pre-fsck").exists());

        // 2. Crash at fsync_dir after rename_noreplace: image untouched, .pre-fsck retired, ENOENT retry syncs dir.
        let (env_c2, img_c2, h0_c2) = repaired_fixture("retire-crash-fsync");
        let h1_c2 = hash_of(&img_c2);
        let mut crash_fsync = Faulty::failing("fsync_dir", 1, Kind::Crash);
        let err = run_ops(&env_c2, &img_c2, false, &mut crash_fsync, || {}).unwrap_err();
        assert!(crate::repair::is_crash(&err));
        assert_eq!(hash_of(&img_c2), h1_c2);
        assert!(!with(&img_c2, ".pre-fsck").exists());
        let retired = retired_backups(&env_c2.dir.0, &base(&img_c2));
        assert_eq!(retired.len(), 1);
        assert_eq!(hash_of(&retired[0]), h0_c2);
        assert_no_rollback(&img_c2);

        let mut fail_retry_fsync = Faulty::failing("fsync_dir", 1, Kind::Error);
        assert!(run_ops(&env_c2, &img_c2, false, &mut fail_retry_fsync, || {}).is_err());
        assert_eq!(hash_of(&img_c2), h1_c2);

        let mut rec_retry = Faulty::default();
        run_ops(&env_c2, &img_c2, false, &mut rec_retry, || {}).unwrap();
        assert_eq!(rec_retry.ops, vec!["fsync_dir"]);
    }

    #[test]
    fn retire_pre_fsck_long_basenames() {
        // 1. 230-byte basename: .pre-fsck fits NAME_MAX, retired primary exceeds it -> hidden .hatos-retired-* fallback.
        let env1 = fixture("retire-long-230");
        let long_230 = format!("{}.img", "a".repeat(226));
        assert_eq!(long_230.len(), 230);
        let img_230 = env1.dir.path(&long_230);
        fs::rename(env1.image(), &img_230).unwrap();
        let h0 = hash_of(&img_230);
        let tag = Cell::new(0);
        let modes = std::cell::RefCell::new(Vec::new());
        fsck(
            &img_230,
            RepairMode::Repair,
            repairer(&tag, &modes),
            &mut RealFs,
        )
        .unwrap();
        let mut args1 = env1.args.clone();
        args1.image = img_230.clone();
        crate::install::run_build(&args1, &env1.parts, env1.size, 4, &mut |_| {}).unwrap();
        assert!(!with(&img_230, ".pre-fsck").exists());
        let retired = retired_backups(&env1.dir.0, &long_230);
        assert_eq!(retired.len(), 1);
        let rname = base(&retired[0]);
        assert!(rname.starts_with(&crate::repair::retired_short_prefix(OsStr::new(&long_230))));
        assert!(!rname.ends_with(".pre-fsck"), "{rname}");
        assert_eq!(hash_of(&retired[0]), h0);
        assert_no_rollback(&img_230);

        // 2. 247-byte basename: <name>.pre-fsck is 256 bytes (ENAMETOOLONG), treated as absent with parent fsync_dir.
        let env2 = fixture("retire-long-247");
        let long_247 = format!("{}.img", "b".repeat(243));
        assert_eq!(long_247.len(), 247);
        let img_247 = env2.dir.path(&long_247);
        fs::rename(env2.image(), &img_247).unwrap();
        let mut rec = Faulty::default();
        let outcome = run_ops(&env2, &img_247, false, &mut rec, || {}).unwrap();
        assert_eq!(outcome, crate::install::Outcome::Updated);
        assert_eq!(rec.ops, vec!["fsync_dir"]);
        assert_no_rollback(&img_247);

        // 3. Path-level ENAMETOOLONG (basename <= NAME_MAX, total path > PATH_MAX) propagates.
        let lock2 = crate::lock::lock_image(&img_247).unwrap();
        let long_dir = format!("{}/", "c".repeat(200)).repeat(22);
        let over_path_max = PathBuf::from(format!("{long_dir}hatos-sd.img.pre-fsck"));
        let err = open_and_lock_pre_fsck(&img_247, &over_path_max, &lock2, PreFsckLockMode::Retire)
            .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENAMETOOLONG));
    }

    #[test]
    fn legacy_pre_fsck_policy_and_subsequent_fresh_repair_rollable() {
        let env1 = fixture("retire-legacy-rollable");
        let img1 = env1.image().to_path_buf();
        let legacy1 = with(&img1, ".pre-fsck");
        fs::copy(&img1, &legacy1).unwrap();
        let h_legacy1 = hash_of(&legacy1);
        poke(&img1, env1.parts[3].offset() + JUNK, &[0x55; 4096]);
        let tag = Cell::new(0);
        let modes = std::cell::RefCell::new(Vec::new());
        let out = fsck(
            &img1,
            RepairMode::Rollback,
            repairer(&tag, &modes),
            &mut RealFs,
        )
        .unwrap();
        assert_eq!(out, RepairOutcome::RolledBack);
        assert_eq!(hash_of(&img1), h_legacy1);

        let env2 = fixture("retire-legacy-then-repair");
        let img2 = env2.image().to_path_buf();
        let legacy2 = with(&img2, ".pre-fsck");
        fs::copy(&img2, &legacy2).unwrap();
        let h_legacy2 = hash_of(&legacy2);
        crate::install::run_build(&env2.args, &env2.parts, env2.size, 4, &mut |_| {}).unwrap();
        assert!(!legacy2.exists());
        let retired = retired_backups(&env2.dir.0, &base(&img2));
        assert_eq!(retired.len(), 1);
        assert_eq!(hash_of(&retired[0]), h_legacy2);

        let h_built = hash_of(&img2);
        repair_with(&env2, &mut RealFs, &tag).unwrap();
        assert_ne!(hash_of(&img2), h_built);
        assert_eq!(hash_of(&with(&img2, ".pre-fsck")), h_built);
        let out = fsck(
            &img2,
            RepairMode::Rollback,
            repairer(&tag, &modes),
            &mut RealFs,
        )
        .unwrap();
        assert_eq!(out, RepairOutcome::RolledBack);
        assert_eq!(hash_of(&img2), h_built);
        assert_eq!(hash_of(&retired[0]), h_legacy2);
    }
}
