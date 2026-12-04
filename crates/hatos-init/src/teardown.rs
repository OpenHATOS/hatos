//! Release switched-root storage after the service manager stops its units.

use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    time::Duration,
};

use hatos_mount::{Entry, MountRecord};

pub trait Ops {
    fn signal(&mut self, signal: i32) -> io::Result<()>;
    fn reap_until(&mut self, timeout: Duration) -> io::Result<bool>;
    fn swaps(&mut self) -> io::Result<Vec<PathBuf>>;
    fn swapoff(&mut self, path: &Path) -> io::Result<()>;
    fn mounts(&mut self) -> io::Result<Vec<MountRecord>>;
    fn fstab(&mut self) -> io::Result<Vec<Entry>>;
    fn unmount(&mut self, path: &Path) -> io::Result<()>;
    fn readonly_root(&mut self) -> io::Result<()>;
    fn sync(&mut self);
}

fn system_mount(path: &Path) -> bool {
    path == Path::new("/")
        || ["/dev", "/proc", "/sys", "/run"]
            .iter()
            .any(|root| path.starts_with(root))
}

fn unmount_order(mounts: &[MountRecord], fstab: &[Entry]) -> Vec<PathBuf> {
    let mut order = Vec::new();
    let mut pending: Vec<_> = mounts
        .iter()
        .rev()
        .filter(|mount| !system_mount(&mount.mount_point))
        .collect();
    // Stable sorting leaves multiple mounts at the same location in reverse
    // mountinfo order. Unmount each layer and put children before their parent.
    pending.sort_by_key(|mount| std::cmp::Reverse(mount.mount_point.components().count()));
    let mut removed = BTreeSet::new();
    for entry in fstab.iter().rev() {
        for mount in &pending {
            if mount.mount_point.starts_with(&entry.target) && removed.insert(mount.id) {
                order.push(mount.mount_point.clone());
            }
        }
    }
    order.extend(
        pending
            .into_iter()
            .filter(|mount| !removed.contains(&mount.id))
            .map(|mount| mount.mount_point.clone()),
    );
    order
}

pub fn release(ops: &mut impl Ops) -> Vec<String> {
    fn record<T>(errors: &mut Vec<String>, phase: &str, result: io::Result<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                errors.push(format!("{phase}: {error}"));
                None
            }
        }
    }
    let mut errors = Vec::new();
    record(
        &mut errors,
        "terminate remaining processes",
        ops.signal(libc::SIGTERM),
    );
    record(
        &mut errors,
        "reap after SIGTERM",
        ops.reap_until(Duration::from_secs(2)),
    );
    record(
        &mut errors,
        "kill remaining processes",
        ops.signal(libc::SIGKILL),
    );
    if record(
        &mut errors,
        "reap after SIGKILL",
        ops.reap_until(Duration::from_secs(5)),
    ) == Some(false)
    {
        errors.push("reap after SIGKILL: children still present after five seconds".into());
    }
    for path in record(&mut errors, "read /proc/swaps", ops.swaps()).unwrap_or_default() {
        record(
            &mut errors,
            &format!("swapoff {}", path.display()),
            ops.swapoff(&path),
        );
    }
    let fstab = record(&mut errors, "read /etc/fstab", ops.fstab()).unwrap_or_default();
    let mounts = record(&mut errors, "read /proc/self/mountinfo", ops.mounts());
    if let Some(mounts) = &mounts {
        for path in unmount_order(mounts, &fstab) {
            record(
                &mut errors,
                &format!("unmount {}", path.display()),
                ops.unmount(&path),
            );
        }
    }
    let root_readonly = mounts
        .iter()
        .flatten()
        .rev()
        .find(|record| record.mount_point == Path::new("/"))
        .is_some_and(|root| {
            root.state.mount_options.iter().any(|option| option == "ro")
                && root.state.super_options.iter().any(|option| option == "ro")
        });
    if !root_readonly {
        record(&mut errors, "remount / read-only", ops.readonly_root());
    }
    ops.sync();
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    const FSTAB: &str =
        "LABEL=hatos-data /data ext4 defaults 0 2\n/data/home /home none bind 0 0\n";
    const MOUNTS: &str = "1 0 179:2 / / ro - ext4 /dev/mmcblk0p2 ro\n\
        2 1 179:4 / /data rw - ext4 /dev/mmcblk0p4 rw\n\
        3 1 179:4 /home /home rw - ext4 /dev/mmcblk0p4 rw\n\
        4 3 0:4 / /home/nested\\040mount rw - tmpfs tmpfs rw\n\
        5 1 0:3 / /run rw - tmpfs tmpfs rw\n";

    #[derive(Default)]
    struct Fake {
        calls: Vec<String>,
        break_shutdown: bool,
        unreadable_mounts: bool,
    }

    impl Ops for Fake {
        fn signal(&mut self, signal: i32) -> io::Result<()> {
            self.calls.push(format!("signal {signal}"));
            Ok(())
        }
        fn reap_until(&mut self, timeout: Duration) -> io::Result<bool> {
            self.calls.push(format!("reap {}", timeout.as_secs()));
            Ok(!self.break_shutdown)
        }
        fn swaps(&mut self) -> io::Result<Vec<PathBuf>> {
            Ok(vec!["/dev/mmcblk0p3".into()])
        }
        fn swapoff(&mut self, path: &Path) -> io::Result<()> {
            self.calls.push(format!("swapoff {}", path.display()));
            if self.break_shutdown {
                return Err(io::Error::other("bad swap"));
            }
            Ok(())
        }
        fn mounts(&mut self) -> io::Result<Vec<MountRecord>> {
            if self.unreadable_mounts {
                return Err(io::ErrorKind::InvalidData.into());
            }
            hatos_mount::parse_mountinfo(MOUNTS)
        }
        fn fstab(&mut self) -> io::Result<Vec<Entry>> {
            hatos_mount::parse(FSTAB).map_err(io::Error::other)
        }
        fn unmount(&mut self, path: &Path) -> io::Result<()> {
            self.calls.push(format!("unmount {}", path.display()));
            if self.break_shutdown && path == Path::new("/home") {
                return Err(io::ErrorKind::ResourceBusy.into());
            }
            Ok(())
        }
        fn readonly_root(&mut self) -> io::Result<()> {
            self.calls.push("remount".into());
            Ok(())
        }
        fn sync(&mut self) {
            self.calls.push("sync".into());
        }
    }

    #[test]
    fn swap_and_mounts_release_before_sync() {
        let mut ops = Fake::default();
        assert_eq!(release(&mut ops), [] as [String; 0]);
        assert_eq!(
            ops.calls,
            [
                "signal 15",
                "reap 2",
                "signal 9",
                "reap 5",
                "swapoff /dev/mmcblk0p3",
                "unmount /home/nested mount",
                "unmount /home",
                "unmount /data",
                "sync",
            ]
        );
    }

    #[test]
    fn failures_are_counted_and_do_not_skip_later_phases() {
        let mut ops = Fake {
            break_shutdown: true,
            ..Fake::default()
        };
        assert_eq!(release(&mut ops).len(), 3);
        assert!(
            ops.calls
                .ends_with(&["unmount /data".into(), "sync".into()])
        );
    }

    #[test]
    fn unreadable_mount_table_still_attempts_a_readonly_root_and_sync() {
        let mut ops = Fake {
            unreadable_mounts: true,
            ..Fake::default()
        };
        let errors = release(&mut ops);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].starts_with("read /proc/self/mountinfo"));
        assert!(ops.calls.ends_with(&["remount".into(), "sync".into()]));
        assert!(!ops.calls.iter().any(|call| call.starts_with("unmount ")));
    }

    #[test]
    fn mount_table_fallback_preserves_stacked_layers_and_excludes_system_mounts() {
        let text = format!("{MOUNTS}6 3 0:5 / /home/nested\\040mount rw - tmpfs tmpfs rw\n");
        let mounts = hatos_mount::parse_mountinfo(&text).unwrap();
        let order = unmount_order(&mounts, &[]);
        assert_eq!(
            order,
            ["/home/nested mount", "/home/nested mount", "/home", "/data"].map(PathBuf::from)
        );
    }
}
