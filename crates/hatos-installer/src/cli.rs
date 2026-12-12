//! A boot argument may restrict the target but can never authorize a write.
use crate::device::Disk;
use anyhow::{Result, bail, ensure};

pub fn select(mut disks: Vec<Disk>, cmdline: &str) -> Result<Disk> {
    let mut requested = None;
    for arg in cmdline
        .split_ascii_whitespace()
        .filter(|a| a.starts_with("hatos.installer."))
    {
        let Some(value) = arg.strip_prefix("hatos.installer.target=") else {
            bail!("unsupported installer option")
        };
        ensure!(
            !value.is_empty() && requested.replace(value).is_none(),
            "missing or ambiguous installation target"
        );
    }
    if let Some(path) = requested {
        disks.retain(|d| d.path() == std::path::Path::new(path));
        ensure!(!disks.is_empty(), "selected NVMe disk {path} not found");
    }
    ensure!(
        disks.len() == 1,
        "select exactly one NVMe disk with hatos.installer.target=/dev/nvme0n1"
    );
    Ok(disks.remove(0))
}

pub enum Action {
    Edit,
    Cancel,
    Install,
}

pub fn input(answer: &mut String, key: u8, challenge: &str) -> Action {
    match key {
        27 => return Action::Cancel,
        8 | 127 => {
            answer.pop();
        }
        b'\r' | b'\n' => {
            return if answer == challenge {
                Action::Install
            } else {
                Action::Cancel
            };
        }
        b' '..=b'~' if answer.len() <= challenge.len() => answer.push(char::from(key)),
        _ => (),
    }
    Action::Edit
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::tests::disk;
    #[test]
    fn boot_options_never_authorize_or_redirect_writes() {
        let arg = "hatos.installer.target=/dev/nvme0n1";
        let mut other = disk();
        other.name = "nvme1n1".into();
        assert!(select(vec![other.clone()], arg).is_err());
        assert!(select(vec![other.clone(), disk()], "quiet").is_err());
        assert_eq!(select(vec![other, disk()], arg).unwrap(), disk());
        for args in [
            format!("{arg} {arg}"),
            format!("{arg} hatos.installer.confirm=yes"),
            "hatos.installer.target=".into(),
        ] {
            assert!(select(vec![disk()], &args).is_err());
        }
    }
    #[test]
    fn only_complete_typed_disk_challenge_allows_install() {
        let expected = "erase nvme0n1";
        for value in ["", "erase nvme1n1", "erase nvme0n1!"] {
            assert!(matches!(
                input(&mut value.into(), 13, expected),
                Action::Cancel
            ));
        }
        let mut answer = String::new();
        for key in b"erase nvme0n2\x7f1" {
            assert!(matches!(input(&mut answer, *key, expected), Action::Edit));
        }
        assert!(matches!(input(&mut answer, 27, expected), Action::Cancel));
        assert!(matches!(input(&mut answer, 13, expected), Action::Install));
    }
}
