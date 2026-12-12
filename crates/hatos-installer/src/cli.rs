//! A boot argument may restrict the target but can never authorize a write.
use anyhow::{Result, bail, ensure};

pub fn target(cmdline: &str) -> Result<Option<&str>> {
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
    Ok(requested)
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
    #[test]
    fn boot_options_never_authorize_or_redirect_writes() {
        let arg = "hatos.installer.target=/dev/nvme0n1";
        assert_eq!(target("quiet").unwrap(), None);
        assert_eq!(target(arg).unwrap(), Some("/dev/nvme0n1"));
        for args in [
            format!("{arg} {arg}"),
            format!("{arg} hatos.installer.confirm=yes"),
            "hatos.installer.target=".into(),
        ] {
            assert!(target(&args).is_err());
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
