//! The allowlist for `debugfs` scripts that `hatos-image` runs.
//!
//! `debugfs` exits 0 after most failed commands and prints some of their
//! errors (for example `ea_rm: Usage: …`, `Need a file to read blocks from.`,
//! `Journal not open.`, `Journal needs recovery, will not add csums.`) only on
//! stdout, between ordinary command output, and it silently ignores some
//! commands (`sif <0> uid 9` prints nothing and changes nothing). Its output
//! cannot be classified reliably, so a script is never passed to `debugfs` as
//! written:
//!
//! 1. [`DebugfsScript::parse`] reads every line into one allowlisted command
//!    with the expected argument count and syntax. Blank lines and `#` comments
//!    in column 1 are dropped. Any other line refuses the whole script, naming
//!    the line.
//! 2. [`DebugfsScript::emit`] writes a normalized script from the parsed
//!    commands only: no comments, no blank lines, single spaces, and every line
//!    far below the 8,191-byte chunk in which `debugfs` reads its input (a
//!    longer line is split, and its tail runs as a command).
//! 3. The caller checks the result on the edited copy before keeping it
//!    ([`DebugfsScript::inode_expectations`], [`check_stat`],
//!    [`DebugfsScript::committed_transactions`]).
//!
//! The commands are the ones the plans need: the journal writer (`jo`, `jw`,
//! `jc`, in one open/close session), `sif` of the inode fields that `stat`
//! shows, `stat`, and `ea_rm` (the ownership pass). Quotes, backslashes, NUL
//! and whitespace other than space and tab are refused, so the split here is
//! the same as the one `debugfs` makes.

use std::{fmt::Write as _, io};

use crate::invalid;

/// The commands a script may use.
pub const ALLOWED_COMMANDS: [&str; 6] = ["jo", "jw", "jc", "sif", "stat", "ea_rm"];

/// The journal incompat bit `csum_v3`.
const JOURNAL_CSUM_V3: u32 = 0x10;

/// The longest word a script may contain, in bytes.
pub const MAX_WORD_BYTES: usize = 1024;

/// The longest normalized command line, in bytes; `debugfs` reads 8,191-byte chunks.
pub const MAX_LINE_BYTES: usize = 4096;

/// An inode field `sif` may set: one whose value `stat` shows, so the edit can be verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InodeField {
    /// `mode`: type and permission bits.
    Mode,
    /// `uid` (low and high halves).
    Uid,
    /// `gid` (low and high halves).
    Gid,
    /// `links_count`.
    LinksCount,
    /// `flags`.
    Flags,
    /// `generation`.
    Generation,
}

impl InodeField {
    const ALL: [Self; 6] = [
        Self::Mode,
        Self::Uid,
        Self::Gid,
        Self::LinksCount,
        Self::Flags,
        Self::Generation,
    ];

    /// The name `debugfs` uses.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Mode => "mode",
            Self::Uid => "uid",
            Self::Gid => "gid",
            Self::LinksCount => "links_count",
            Self::Flags => "flags",
            Self::Generation => "generation",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.name() == name)
    }
}

/// One allowlisted command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `jo [-c]`.
    JournalOpen {
        /// `-c`: add `csum_v3` checksums.
        checksums: bool,
    },
    /// `jw [-b LIST] [-r LIST] [-c] [FILE]`.
    JournalWrite {
        /// `-b`: the blocks to log.
        blocks: Option<String>,
        /// `-r`: the blocks to revoke.
        revoke: Option<String>,
        /// `-c`: leave the transaction uncommitted.
        no_commit: bool,
        /// The data file, exactly when `blocks` is given.
        file: Option<String>,
    },
    /// `jc`.
    JournalClose,
    /// `sif PATH FIELD VALUE`.
    SetInodeField {
        /// The inode, as `debugfs` names it.
        path: String,
        /// The field.
        field: InodeField,
        /// The value as written (decimal, `0x` hex or `0` octal).
        text: String,
        /// The parsed value.
        value: u64,
    },
    /// `stat PATH`.
    Stat {
        /// The inode.
        path: String,
    },
    /// `ea_rm PATH ATTR...`.
    EaRm {
        /// The inode.
        path: String,
        /// The attributes to remove.
        attrs: Vec<String>,
    },
}

impl Command {
    fn emit(&self, out: &mut String) {
        let _ = match self {
            Self::JournalOpen { checksums } => {
                writeln!(out, "jo{}", if *checksums { " -c" } else { "" })
            }
            Self::JournalWrite {
                blocks,
                revoke,
                no_commit,
                file,
            } => {
                out.push_str("jw");
                if let Some(list) = blocks {
                    let _ = write!(out, " -b {list}");
                }
                if let Some(list) = revoke {
                    let _ = write!(out, " -r {list}");
                }
                if *no_commit {
                    out.push_str(" -c");
                }
                if let Some(file) = file {
                    let _ = write!(out, " {file}");
                }
                writeln!(out)
            }
            Self::JournalClose => writeln!(out, "jc"),
            Self::SetInodeField {
                path, field, text, ..
            } => writeln!(out, "sif {path} {} {text}", field.name()),
            Self::Stat { path } => writeln!(out, "stat {path}"),
            Self::EaRm { path, attrs } => writeln!(out, "ea_rm {path} {}", attrs.join(" ")),
        };
    }
}

/// A parsed, allowlisted script.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DebugfsScript {
    /// The commands, in order.
    pub commands: Vec<Command>,
}

impl DebugfsScript {
    /// Parse `text` against the allowlist.
    ///
    /// # Errors
    /// The first refused line, by number, with the reason.
    pub fn parse(text: &str) -> io::Result<Self> {
        let mut parser = Parser::default();
        let mut last = 0;
        for (index, line) in text.lines().enumerate() {
            last = index + 1;
            parser.line(line).map_err(|why| {
                invalid(format!(
                    "debugfs script line {last} ({}): {why}",
                    shown(line)
                ))
            })?;
        }
        if parser.journal == Journal::Open {
            return Err(invalid(format!(
                "debugfs script line {last}: the journal opened by `jo` is never closed with `jc`"
            )));
        }
        Ok(Self {
            commands: parser.commands,
        })
    }

    /// The normalized script: one line per command, nothing else.
    #[must_use]
    pub fn emit(&self) -> String {
        let mut out = String::new();
        for command in &self.commands {
            command.emit(&mut out);
        }
        out
    }

    /// True when the script opens the journal (`jo`).
    #[must_use]
    pub fn opens_journal(&self) -> bool {
        self.commands
            .iter()
            .any(|c| matches!(c, Command::JournalOpen { .. }))
    }

    /// True when the script asks for journal checksums (`jo -c`).
    #[must_use]
    pub fn wants_journal_checksums(&self) -> bool {
        self.commands
            .iter()
            .any(|c| matches!(c, Command::JournalOpen { checksums: true }))
    }

    /// The number of committed transactions the script writes: one per `jw`
    /// without `-c`.
    #[must_use]
    pub fn committed_transactions(&self) -> usize {
        self.commands
            .iter()
            .filter(|c| {
                matches!(
                    c,
                    Command::JournalWrite {
                        no_commit: false,
                        ..
                    }
                )
            })
            .count()
    }

    /// Check the journal after the script ran: `logdump` listed `before`
    /// committed transactions before it and `after` after it, and the journal
    /// superblock's incompat mask is `incompat`. The script must have added
    /// exactly [`Self::committed_transactions`], with `csum_v3` when `jo -c` asked.
    ///
    /// # Errors
    /// What differs.
    pub fn check_journal(&self, before: usize, after: usize, incompat: u32) -> Result<(), String> {
        let wrote = self.committed_transactions();
        if after.checked_sub(before) != Some(wrote) {
            return Err(format!(
                "`logdump` lists {after} committed transactions after the script and {before} before it, but the script commits {wrote}"
            ));
        }
        if self.wants_journal_checksums() && incompat & JOURNAL_CSUM_V3 == 0 {
            return Err(format!(
                "`jo -c` asked for csum_v3, but the journal's incompat mask is 0x{incompat:x}"
            ));
        }
        Ok(())
    }

    /// The final value of every `(path, field)` that a `sif` sets, in the order
    /// first set (a later `sif` of the same pair replaces the earlier value).
    #[must_use]
    pub fn inode_expectations(&self) -> Vec<(String, InodeField, u64)> {
        let mut out: Vec<(String, InodeField, u64)> = Vec::new();
        for command in &self.commands {
            if let Command::SetInodeField {
                path, field, value, ..
            } = command
            {
                match out.iter_mut().find(|(p, f, _)| p == path && f == field) {
                    Some(slot) => slot.2 = *value,
                    None => out.push((path.clone(), *field, *value)),
                }
            }
        }
        out
    }
}

/// Check `text` against the allowlist.
///
/// # Errors
/// As [`DebugfsScript::parse`].
pub fn check_debugfs_script(text: &str) -> io::Result<()> {
    DebugfsScript::parse(text).map(|_| ())
}

/// A line for an error message, cut short (a refused line may be very long).
fn shown(line: &str) -> String {
    const SHOWN: usize = 80;
    match line.char_indices().nth(SHOWN) {
        Some((at, _)) => format!("{:?}…", &line[..at]),
        None => format!("{line:?}"),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
enum Journal {
    #[default]
    Unopened,
    Open,
    Closed,
}

#[derive(Default)]
struct Parser {
    commands: Vec<Command>,
    journal: Journal,
}

impl Parser {
    fn line(&mut self, line: &str) -> Result<(), String> {
        if line.starts_with('#') || line.trim_matches([' ', '\t']).is_empty() {
            return Ok(());
        }
        if line.chars().any(|c| {
            matches!(c, '"' | '\'' | '\\' | '\0') || (c.is_whitespace() && c != ' ' && c != '\t')
        }) {
            return Err(
                "quotes, backslashes, NUL and whitespace other than space and tab are not allowed"
                    .into(),
            );
        }
        let words: Vec<&str> = line.split([' ', '\t']).filter(|w| !w.is_empty()).collect();
        if let Some(long) = words.iter().find(|w| w.len() > MAX_WORD_BYTES) {
            return Err(format!(
                "a word of {} bytes is longer than {MAX_WORD_BYTES}",
                long.len()
            ));
        }
        let (command, args) = words.split_first().ok_or("empty line")?;
        let parsed = self.command(command, args)?;
        let mut text = String::new();
        parsed.emit(&mut text);
        if text.len() > MAX_LINE_BYTES {
            return Err(format!(
                "the command is {} bytes, longer than {MAX_LINE_BYTES}",
                text.len()
            ));
        }
        self.commands.push(parsed);
        Ok(())
    }

    fn command(&mut self, command: &str, args: &[&str]) -> Result<Command, String> {
        match command {
            "jo" => {
                let checksums = match args {
                    [] => false,
                    ["-c"] => true,
                    _ => return Err("`jo` takes only `-c`".into()),
                };
                match self.journal {
                    Journal::Open => return Err("the journal is already open".into()),
                    Journal::Closed => {
                        return Err(
                            "a script may open the journal once (a second `jo` would run on a journal that needs recovery)"
                                .into(),
                        );
                    }
                    Journal::Unopened => self.journal = Journal::Open,
                }
                Ok(Command::JournalOpen { checksums })
            }
            "jc" => {
                if !args.is_empty() {
                    return Err("`jc` takes no arguments".into());
                }
                if self.journal != Journal::Open {
                    return Err("`jc` without `jo`".into());
                }
                self.journal = Journal::Closed;
                Ok(Command::JournalClose)
            }
            "jw" => {
                if self.journal != Journal::Open {
                    return Err("`jw` without `jo`".into());
                }
                parse_jw(args)
            }
            "sif" => match args {
                [path, field, value] if is_path(path) => {
                    let field = InodeField::from_name(field).ok_or_else(|| {
                        format!(
                            "`sif` field {field:?} cannot be verified with `stat` (allowed: {})",
                            InodeField::ALL.map(InodeField::name).join(", ")
                        )
                    })?;
                    let parsed = parse_number(value).ok_or_else(|| {
                        format!("`sif` value {value:?} is not a decimal, 0x hex or 0 octal number")
                    })?;
                    Ok(Command::SetInodeField {
                        path: (*path).to_owned(),
                        field,
                        text: (*value).to_owned(),
                        value: parsed,
                    })
                }
                _ => Err("`sif` takes a file, a field name and a value".into()),
            },
            "stat" => match args {
                [path] if is_path(path) => Ok(Command::Stat {
                    path: (*path).to_owned(),
                }),
                _ => Err("`stat` takes one file".into()),
            },
            "ea_rm" => match args {
                [path, attrs @ ..]
                    if is_path(path) && !attrs.is_empty() && attrs.iter().all(is_word) =>
                {
                    Ok(Command::EaRm {
                        path: (*path).to_owned(),
                        attrs: attrs.iter().map(|a| (*a).to_owned()).collect(),
                    })
                }
                _ => Err("`ea_rm` takes a file and at least one attribute".into()),
            },
            _ => Err(format!(
                "`{command}` is not an allowed command (allowed: {})",
                ALLOWED_COMMANDS.join(", ")
            )),
        }
    }
}

/// `jw [-b blocks] [-r revoke-blocks] [-c] [file]`: options first, each once;
/// a file exactly when `-b` gives blocks; at least one of `-b` and `-r`.
fn parse_jw(args: &[&str]) -> Result<Command, String> {
    let (mut blocks, mut revoke, mut no_commit) = (None, None, false);
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        let twice = || Err(format!("`jw` option {flag} given twice"));
        let slot = match *flag {
            "-c" => {
                if no_commit {
                    return twice();
                }
                no_commit = true;
                rest = tail;
                continue;
            }
            "-b" => &mut blocks,
            "-r" => &mut revoke,
            _ => break,
        };
        if slot.is_some() {
            return twice();
        }
        match tail {
            [list, after @ ..] if is_block_list(list) => {
                *slot = Some((*list).to_owned());
                rest = after;
            }
            _ => {
                return Err(format!(
                    "`jw {flag}` needs a block list such as 12 or 12,14-16"
                ));
            }
        }
    }
    let file = match (&blocks, &revoke, rest) {
        (Some(_), _, [file]) if is_path(file) => Some((*file).to_owned()),
        (Some(_), ..) => {
            return Err("`jw -b` needs exactly one data file after the options".into());
        }
        (None, Some(_), []) => None,
        (None, Some(_), _) => return Err("`jw -r` without `-b` takes no file".into()),
        (None, None, _) => return Err("`jw` needs `-b` blocks or `-r` revoke blocks".into()),
    };
    Ok(Command::JournalWrite {
        blocks,
        revoke,
        no_commit,
        file,
    })
}

/// `12`, `12,14` or `12-16`: what `debugfs` reads as a block list.
fn is_block_list(text: &str) -> bool {
    let number = |n: &str| !n.is_empty() && n.len() <= 20 && n.bytes().all(|b| b.is_ascii_digit());
    text.split(',').all(|item| match item.split_once('-') {
        Some((a, b)) => number(a) && number(b),
        None => number(item),
    })
}

/// A number as `strtoull(text, NULL, 0)` reads it, with nothing left over:
/// decimal, `0x` hex or `0` octal.
fn parse_number(text: &str) -> Option<u64> {
    let (digits, radix) =
        if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            (hex, 16)
        } else if text.len() > 1 && text.starts_with('0') {
            (&text[1..], 8)
        } else {
            (text, 10)
        };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    u64::from_str_radix(digits, radix).ok()
}

fn is_word(text: &&str) -> bool {
    !text.is_empty() && !text.starts_with('-')
}

fn is_path(text: &&str) -> bool {
    is_word(text) && !text.starts_with('#')
}

/// The first `debugfs` stdout line that is an allowlisted command's usage
/// message (`ea_rm: Usage: …`), a second guard behind [`DebugfsScript::parse`].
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

/// The word after `key` in `block`.
fn word_after<'a>(block: &'a str, key: &str) -> Option<&'a str> {
    let at = block.find(key)? + key.len();
    block[at..].split_whitespace().next()
}

/// The `Type:` name `debugfs stat` shows for the type bits of `mode`.
fn type_name(mode: u64) -> &'static str {
    match mode & 0o170_000 {
        0o040_000 => "directory",
        0o100_000 => "regular",
        0o120_000 => "symlink",
        0o020_000 => "character special",
        0o060_000 => "block special",
        0o010_000 => "FIFO",
        0o140_000 => "socket",
        _ => "bad type",
    }
}

/// Check that `block`, the output of `debugfs stat`, shows `field` equal to
/// `value`.
///
/// # Errors
/// What `stat` showed instead, or that it showed no such field.
pub fn check_stat(block: &str, field: InodeField, value: u64) -> Result<(), String> {
    let missing = || format!("`stat` shows no {} (the inode was not found)", field.name());
    let number = |key: &str, radix: u32| -> Result<u64, String> {
        let word = word_after(block, key).ok_or_else(missing)?;
        let digits = if radix == 16 {
            word.strip_prefix("0x").unwrap_or(word)
        } else {
            word
        };
        let n = i64::from_str_radix(digits, radix)
            .map_err(|_| format!("`stat` shows {key} {word}, not a number"))?;
        // `User:` and `Group:` are printed signed (`%5d`): -1 is 4294967295.
        Ok(u64::try_from(n).unwrap_or_else(|_| n.rem_euclid(1 << 32).unsigned_abs()))
    };
    let (shown, expected) = match field {
        InodeField::Mode => {
            let kind = block
                .find("Type: ")
                .and_then(|at| {
                    let rest = &block[at + 6..];
                    rest.find("Mode:").map(|end| rest[..end].trim())
                })
                .ok_or_else(missing)?;
            let perms = number("Mode:", 8)?;
            (
                format!("{kind} {perms:04o}"),
                if value > 0xffff {
                    format!("{value:o} (wider than the 16-bit field)")
                } else {
                    format!("{} {:04o}", type_name(value), value & 0o7777)
                },
            )
        }
        InodeField::Uid => (number("User:", 10)?.to_string(), value.to_string()),
        InodeField::Gid => (number("Group:", 10)?.to_string(), value.to_string()),
        InodeField::LinksCount => (number("Links:", 10)?.to_string(), value.to_string()),
        InodeField::Flags => (
            format!("0x{:x}", number("Flags:", 16)?),
            format!("0x{value:x}"),
        ),
        InodeField::Generation => (number("Generation:", 10)?.to_string(), value.to_string()),
    };
    if shown == expected {
        Ok(())
    } else {
        Err(format!(
            "`stat` shows {} {shown}, the script set {expected}",
            field.name()
        ))
    }
}
