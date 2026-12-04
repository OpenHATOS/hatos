//! The allowlist for `debugfs` scripts that `hatos-image` runs.
//!
//! `debugfs` exits 0 after most failed commands and prints some of their
//! errors (for example `ea_rm: Usage: …`, `Need a file to read blocks from.`,
//! `Journal not open.`) only on stdout, between ordinary command output. Its
//! output cannot be classified reliably, so every script is checked **before**
//! `debugfs` runs: each line is blank, a `#` comment in column 1, or one
//! allowlisted command whose arguments have the expected count and syntax.
//! Any other line refuses the whole script, naming the line.
//!
//! The commands are the ones the plans need: the journal writer (`jo`, `jw`,
//! `jc`, in one open/close session), `sif`, `stat`, and `ea_rm` (the ownership
//! pass). Quotes and backslashes are refused, so the whitespace split here is
//! the same as the one `debugfs` makes.

use std::io;

use crate::invalid;

/// The commands a script may use.
pub const ALLOWED_COMMANDS: [&str; 6] = ["jo", "jw", "jc", "sif", "stat", "ea_rm"];

/// Check `text` against the allowlist.
///
/// # Errors
/// The first refused line, by number, with the reason.
pub fn check_debugfs_script(text: &str) -> io::Result<()> {
    let mut journal_open = false;
    let mut last = 0;
    for (index, line) in text.lines().enumerate() {
        last = index + 1;
        check_line(line, &mut journal_open)
            .map_err(|why| invalid(format!("debugfs script line {last} ({line:?}): {why}")))?;
    }
    if journal_open {
        return Err(invalid(format!(
            "debugfs script line {last}: the journal opened by `jo` is never closed with `jc`"
        )));
    }
    Ok(())
}

fn check_line(line: &str, journal_open: &mut bool) -> Result<(), String> {
    if line.starts_with('#') || line.trim().is_empty() {
        return Ok(());
    }
    if line
        .chars()
        .any(|c| c == '"' || c == '\'' || c == '\\' || (c.is_control() && c != '\t'))
    {
        return Err("quotes, backslashes and control characters are not allowed".into());
    }
    let mut words = line.split_whitespace();
    let command = words.next().unwrap_or_default();
    let args: Vec<&str> = words.collect();
    match command {
        "jo" => {
            if !matches!(args.as_slice(), [] | ["-c"]) {
                return Err("`jo` takes only `-c`".into());
            }
            if *journal_open {
                return Err("the journal is already open".into());
            }
            *journal_open = true;
        }
        "jc" => {
            if !args.is_empty() {
                return Err("`jc` takes no arguments".into());
            }
            if !*journal_open {
                return Err("`jc` without `jo`".into());
            }
            *journal_open = false;
        }
        "jw" => {
            if !*journal_open {
                return Err("`jw` without `jo`".into());
            }
            check_jw(&args)?;
        }
        "sif" => match args.as_slice() {
            [path, field, value] if is_path(path) && is_field(field) && is_word(value) => {}
            _ => return Err("`sif` takes a file, a field name and a value".into()),
        },
        "stat" => match args.as_slice() {
            [path] if is_path(path) => {}
            _ => return Err("`stat` takes one file".into()),
        },
        "ea_rm" => match args.as_slice() {
            [path, attrs @ ..]
                if is_path(path) && !attrs.is_empty() && attrs.iter().all(is_word) => {}
            _ => return Err("`ea_rm` takes a file and at least one attribute".into()),
        },
        _ => {
            return Err(format!(
                "`{command}` is not an allowed command (allowed: {})",
                ALLOWED_COMMANDS.join(", ")
            ));
        }
    }
    Ok(())
}

/// `jw [-b blocks] [-r revoke-blocks] [-c] [file]`: options first, each once;
/// a file exactly when `-b` gives blocks; at least one of `-b` and `-r`.
fn check_jw(args: &[&str]) -> Result<(), String> {
    let (mut blocks, mut revoke, mut no_commit) = (false, false, false);
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        let seen = match *flag {
            "-b" => &mut blocks,
            "-r" => &mut revoke,
            "-c" => &mut no_commit,
            _ => break,
        };
        if *seen {
            return Err(format!("`jw` option {flag} given twice"));
        }
        *seen = true;
        rest = tail;
        if *flag != "-c" {
            match rest {
                [list, tail @ ..] if is_block_list(list) => rest = tail,
                _ => {
                    return Err(format!(
                        "`jw {flag}` needs a block list such as 12 or 12,14-16"
                    ));
                }
            }
        }
    }
    match (blocks, revoke, rest) {
        (true, _, [file]) if is_path(file) => Ok(()),
        (true, ..) => Err("`jw -b` needs exactly one data file after the options".into()),
        (false, true, []) => Ok(()),
        (false, true, _) => Err("`jw -r` without `-b` takes no file".into()),
        (false, false, _) => Err("`jw` needs `-b` blocks or `-r` revoke blocks".into()),
    }
}

/// `12`, `12,14` or `12-16`: what `debugfs` reads as a block list.
fn is_block_list(text: &str) -> bool {
    let number = |n: &str| !n.is_empty() && n.len() <= 20 && n.bytes().all(|b| b.is_ascii_digit());
    text.split(',').all(|item| match item.split_once('-') {
        Some((a, b)) => number(a) && number(b),
        None => number(item),
    })
}

fn is_word(text: &&str) -> bool {
    !text.is_empty() && !text.starts_with('-')
}

fn is_path(text: &&str) -> bool {
    is_word(text) && !text.starts_with('#')
}

/// An inode field name, optionally indexed (`block[2]`).
fn is_field(text: &&str) -> bool {
    let (name, index) = match text.split_once('[') {
        Some((name, rest)) => (name, Some(rest)),
        None => (*text, None),
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && index.is_none_or(|i| {
            i.strip_suffix(']')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// The first `debugfs` stdout line that is an allowlisted command's usage
/// message (`ea_rm: Usage: …`), a second guard behind [`check_debugfs_script`].
#[must_use]
pub fn usage_line(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .find(|line| {
            line.split_once(": Usage:")
                .is_some_and(|(command, _)| ALLOWED_COMMANDS.contains(&command))
        })
        .map(str::to_owned)
}
