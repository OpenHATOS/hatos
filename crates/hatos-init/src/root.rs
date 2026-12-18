//! Read-only root selection and the reversible portion of the PID 1 handoff.

use std::{
    fs, io,
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const ROOT: &str = "/sysroot";
pub const STAGE_LOG: &str = "/run/hatos/stage1.log";
pub const SWITCHED_ARG: &str = "--switched-root";
pub const CONSOLE: &str = "console.target";

#[derive(Debug, PartialEq, Eq)]
pub enum BootPlan<'a> {
    Switch(&'a str),
    Recovery,
    Start(&'a str),
}

pub fn boot_plan(cmdline: &str, full_system: bool) -> BootPlan<'_> {
    if let Some(spec) = super::boot_option(cmdline, "hatos.root=") {
        let layout = super::boot_option(cmdline, "hatos.layout=");
        BootPlan::Switch(physical_root_spec(spec, layout))
    } else if full_system {
        BootPlan::Start(super::boot_target(cmdline))
    } else {
        BootPlan::Recovery
    }
}

// The selector names the physical slot. An OTA image can carry either slot's
// original ext4 label, so an A/B boot must resolve by partition number.
fn physical_root_spec<'a>(spec: &'a str, layout: Option<&str>) -> &'a str {
    match (spec, layout) {
        ("LABEL=hatos-root-a", Some("uefi-ab")) => "/dev/vda5",
        ("LABEL=hatos-root-b", Some("uefi-ab")) => "/dev/vda6",
        ("LABEL=hatos-root-a", Some("ab2")) => "/dev/mmcblk0p5",
        ("LABEL=hatos-root-b", Some("ab2")) => "/dev/mmcblk0p6",
        ("LABEL=hatos-root-a", _) => "/dev/mmcblk0p2",
        ("LABEL=hatos-root-b", _) => "/dev/mmcblk0p3",
        _ => spec,
    }
}

fn find_block(spec: &str) -> io::Result<PathBuf> {
    let device = hatos_mount::resolve_spec(spec, Path::new("/sys/class/block"), Path::new("/dev"))?;
    if !fs::metadata(&device)?.file_type().is_block_device() {
        return Err(io::Error::other(format!(
            "{} is not a block device",
            device.display()
        )));
    }
    Ok(device)
}

fn wait_for_root(
    spec: &str,
    mut resolve: impl FnMut(&str) -> io::Result<PathBuf>,
    mut wait: impl FnMut() -> bool,
) -> io::Result<PathBuf> {
    loop {
        match resolve(spec) {
            Err(error) if error.kind() == io::ErrorKind::NotFound && wait() => (),
            result => return result,
        }
    }
}

pub fn root_device(spec: &str) -> io::Result<PathBuf> {
    let deadline = Instant::now() + Duration::from_secs(10);
    wait_for_root(spec, find_block, || {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(100)));
        true
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Mount,
    Preflight,
    Record,
    Move(&'static str, &'static str),
    Chdir(&'static str),
    Pivot,
    Unmount,
    Detach,
}

impl Step {
    fn undo(self) -> Option<Self> {
        match self {
            Self::Mount => Some(Self::Unmount),
            Self::Move(source, target) => Some(Self::Move(target, source)),
            Self::Chdir(_) => Some(Self::Chdir("/")),
            _ => None,
        }
    }
}

const BEFORE_PIVOT: &[Step] = &[
    Step::Mount,
    Step::Preflight,
    Step::Record,
    Step::Move("/dev", "/sysroot/dev"),
    Step::Move("/proc", "/sysroot/proc"),
    Step::Move("/sys", "/sysroot/sys"),
    Step::Move("/run", "/sysroot/run"),
    Step::Chdir(ROOT),
    Step::Pivot,
];

#[derive(Debug)]
pub struct Recovery {
    pub error: String,
    pub undo_errors: Vec<String>,
}

/// Run the mount moves before committing, then detach the old root.
/// The caller stays in the new root even when one of the post-pivot calls fails.
pub fn switch_root(
    mut perform: impl FnMut(Step) -> io::Result<()>,
) -> Result<Vec<String>, Recovery> {
    for (index, &step) in BEFORE_PIVOT.iter().enumerate() {
        if let Err(error) = perform(step) {
            let undo_errors = BEFORE_PIVOT[..index]
                .iter()
                .rev()
                .filter_map(|step| step.undo())
                .filter_map(|step| perform(step).err().map(|err| format!("{step:?}: {err}")))
                .collect();
            return Err(Recovery {
                error: format!("{step:?}: {error}"),
                undo_errors,
            });
        }
    }
    Ok([Step::Detach, Step::Chdir("/")]
        .into_iter()
        .filter_map(|step| {
            perform(step)
                .err()
                .map(|error| format!("{step:?}: {error}"))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selector_slot_names_resolve_to_the_layouts_fixed_partitions() {
        for (cmdline, device) in [
            ("hatos.root=LABEL=hatos-root-a", "/dev/mmcblk0p2"),
            ("hatos.root=LABEL=hatos-root-b", "/dev/mmcblk0p3"),
            (
                "hatos.root=LABEL=hatos-root-a hatos.layout=ab2",
                "/dev/mmcblk0p5",
            ),
            (
                "hatos.root=LABEL=hatos-root-b hatos.layout=ab2",
                "/dev/mmcblk0p6",
            ),
            (
                "hatos.root=LABEL=hatos-root-a hatos.layout=uefi-ab",
                "/dev/vda5",
            ),
            (
                "hatos.root=LABEL=hatos-root-b hatos.layout=uefi-ab",
                "/dev/vda6",
            ),
        ] {
            assert_eq!(boot_plan(cmdline, false), BootPlan::Switch(device));
        }
    }

    #[test]
    fn root_option_and_test_archive_select_distinct_paths() {
        assert_eq!(
            boot_plan(
                "hatos.root=LABEL=hatos-root hatos.target=graphical.target",
                false
            ),
            BootPlan::Switch("LABEL=hatos-root")
        );
        let cmdline = "fake.hatos.root=x hatos.target=graphical.target";
        assert_eq!(boot_plan(cmdline, false), BootPlan::Recovery);
        assert_eq!(
            boot_plan(cmdline, true),
            BootPlan::Start("graphical.target")
        );
    }

    #[test]
    fn root_device_retries_only_absence() {
        let missing = || io::Error::from(io::ErrorKind::NotFound);
        let mut polls = 0;
        let path = wait_for_root(
            "LABEL=root",
            |_| {
                polls += 1;
                if polls == 3 {
                    Ok(PathBuf::from("/dev/mmcblk0p2"))
                } else {
                    Err(missing())
                }
            },
            || true,
        )
        .unwrap();
        assert_eq!(path, Path::new("/dev/mmcblk0p2"));
        assert_eq!(
            wait_for_root("/dev/missing", |_| Err(missing()), || false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            wait_for_root(
                "LABEL=duplicate",
                |_| Err(io::ErrorKind::InvalidData.into()),
                || panic!("ambiguous root must not be retried")
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn failures_before_commit_reverse_completed_moves() {
        use Step::{Chdir, Mount, Move, Pivot, Preflight, Record, Unmount};
        let steps = [
            (Mount, vec![]),
            (Preflight, vec![Unmount]),
            (Record, vec![Unmount]),
            (Move("/dev", "/sysroot/dev"), vec![Unmount]),
            (
                Move("/proc", "/sysroot/proc"),
                vec![Move("/sysroot/dev", "/dev"), Unmount],
            ),
            (
                Move("/sys", "/sysroot/sys"),
                vec![
                    Move("/sysroot/proc", "/proc"),
                    Move("/sysroot/dev", "/dev"),
                    Unmount,
                ],
            ),
            (
                Move("/run", "/sysroot/run"),
                vec![
                    Move("/sysroot/sys", "/sys"),
                    Move("/sysroot/proc", "/proc"),
                    Move("/sysroot/dev", "/dev"),
                    Unmount,
                ],
            ),
            (
                Chdir(ROOT),
                vec![
                    Move("/sysroot/run", "/run"),
                    Move("/sysroot/sys", "/sys"),
                    Move("/sysroot/proc", "/proc"),
                    Move("/sysroot/dev", "/dev"),
                    Unmount,
                ],
            ),
            (
                Pivot,
                vec![
                    Chdir("/"),
                    Move("/sysroot/run", "/run"),
                    Move("/sysroot/sys", "/sys"),
                    Move("/sysroot/proc", "/proc"),
                    Move("/sysroot/dev", "/dev"),
                    Unmount,
                ],
            ),
        ];
        for (failed, rollback) in steps {
            let mut seen = vec![];
            let error = switch_root(|step| {
                seen.push(step);
                if step == failed {
                    Err(io::Error::other("injected"))
                } else {
                    Ok(())
                }
            })
            .expect_err("pre-commit failure");
            let index = seen.iter().position(|step| *step == failed).unwrap();
            assert_eq!(seen[index + 1..], rollback);
            assert_eq!(error.undo_errors, [] as [String; 0]);
        }
    }

    #[test]
    fn rollback_reports_a_failed_move_and_still_unmounts() {
        let mut unmounted = false;
        let result = switch_root(|step| match step {
            Step::Pivot | Step::Move("/sysroot/run", "/run") => Err(io::Error::other("injected")),
            Step::Unmount => {
                unmounted = true;
                Ok(())
            }
            _ => Ok(()),
        });
        let error = result.expect_err("pivot failed");
        assert_eq!(
            error.undo_errors,
            ["Move(\"/sysroot/run\", \"/run\"): injected"]
        );
        assert!(unmounted);
    }

    #[test]
    fn post_commit_errors_never_trigger_rollback() {
        let mut seen = vec![];
        let errors = switch_root(|step| {
            seen.push(step);
            match step {
                Step::Detach | Step::Chdir("/") => Err(io::Error::other("injected")),
                _ => Ok(()),
            }
        })
        .expect("pivot succeeded");
        assert_eq!(errors, ["Detach: injected", "Chdir(\"/\"): injected"]);
        assert!(!seen.contains(&Step::Unmount));
        assert!(seen.ends_with(&[Step::Pivot, Step::Detach, Step::Chdir("/")]));
    }
}
