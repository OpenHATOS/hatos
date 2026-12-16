//! Opt-in regression for Linux NFSv4.2 with server-side locking.
use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

use super::support::ofd_lock;
use crate::{
    install::{current_euid, retire_pre_fsck},
    lock::{lock_image, try_lock},
    repair::{PreFsckLockMode, PublishFs, RealFs, open_and_lock_pre_fsck},
};

// Evaluate the sibling lock without changing the production lock protocol.
// The candidate assumes that both retirees use the same stable sibling.
fn check_sibling_lock(pre: &Path, writer: &File, sibling: &Path) {
    let reader = File::open(pre).unwrap();
    ofd_lock(&reader, libc::F_RDLCK, 0, 0);
    let first = File::create_new(sibling).unwrap();
    assert!(try_lock(&first).unwrap());
    let peer = OpenOptions::new()
        .read(true)
        .write(true)
        .open(sibling)
        .unwrap();
    assert!(!try_lock(&peer).unwrap(), "second retiree got the sibling");
    assert!(!try_lock(writer).unwrap(), "writer got the backup");

    // Even with peer serialization, the publication step is unsupported.
    let retired = pre.with_extension("retired");
    let err = RealFs.rename_noreplace(pre, &retired).unwrap_err();
    assert!(
        matches!(err.raw_os_error(), Some(libc::EINVAL | libc::EOPNOTSUPP)),
        "{err}"
    );
    assert!(!retired.try_exists().unwrap());

    drop(first);
    assert!(try_lock(&peer).unwrap(), "sibling was not released");
    assert!(!try_lock(writer).unwrap(), "read lock released too soon");
    drop(reader);
    assert!(try_lock(writer).unwrap(), "backup was not released");
}

#[test]
#[ignore = "requires a writable Linux NFSv4.2 test directory and a non-root user"]
fn readonly_retirement_on_nfs() {
    assert_ne!(current_euid(), 0, "run as a non-root user");
    let root = std::env::var_os("HATOS_TEST_NFS_DIR").expect("use just test-image-nfs DIR");
    let root = Path::new(&root);
    assert_eq!(
        rustix::fs::statfs(root).unwrap().f_type,
        rustix::fs::NFS_SUPER_MAGIC
    );
    let dir = tempfile::Builder::new()
        .prefix("hatos-nfs-")
        .tempdir_in(root)
        .unwrap();
    let root = dir.path();
    let image = root.join("card.img");
    let pre = root.join("card.img.pre-fsck");
    fs::write(&image, b"current").unwrap();
    fs::write(&pre, b"prior").unwrap();
    let image_lock = lock_image(&image).unwrap();
    let writer = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&pre)
        .unwrap();
    fs::set_permissions(&pre, fs::Permissions::from_mode(0o444)).unwrap();
    let original = pre.metadata().unwrap();

    let rollback =
        open_and_lock_pre_fsck(&image, &pre, &image_lock, PreFsckLockMode::ExclusiveWrite);
    assert_eq!(rollback.unwrap_err().kind(), ErrorKind::PermissionDenied);
    let retire = || retire_pre_fsck(&image, &image_lock, None, &mut RealFs).unwrap_err();
    assert_eq!(retire().raw_os_error(), Some(libc::EBADF));
    check_sibling_lock(&pre, &writer, &root.join("sibling"));
    assert_eq!(retire().kind(), ErrorKind::WouldBlock);
    drop(writer);

    assert_eq!(fs::read(&image).unwrap(), b"current");
    assert_eq!(fs::read(&pre).unwrap(), b"prior");
    let after = pre.metadata().unwrap();
    assert_eq!(
        (after.ino(), after.mode()),
        (original.ino(), original.mode())
    );
}
