//! Parser for the gap-list log line written when `hatos.syscall-log=1` is set.
//!
//! The grammar is specified in `specs/001-firefox-on-hatos/contracts/commands.md`:
//!
//! ```text
//! HATOS gap: kind=<syscall|option|path|fault|process> name=<name> result=<errno> pid=<n> comm=<name> [count=<n>]
//! ```
//!
//! `scripts/firefox_gaps.py` implements the same grammar for the host tool, and both
//! read `tests/fixtures/firefox_gap_lines.txt`, so the two cannot drift apart unnoticed.

use std::fmt;

/// The prefix that marks a gap line. Other serial lines are not gap lines.
pub const PREFIX: &str = "HATOS gap: ";
/// Longest accepted process name (the kernel's `comm` is 15 bytes plus NUL).
pub const COMM_MAX: usize = 15;
/// Longest accepted name, in bytes.
pub const NAME_MAX: usize = 4096;

/// The category of a refused request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A system call number or name.
    Syscall,
    /// A `prctl`-style option, written as `<call>:<level>:<option>`.
    Option,
    /// A path that was not found or not allowed.
    Path,
    /// A CPU fault that was reported as a refused request.
    Fault,
    /// A fork, clone or execve the kernel refused, named `<call>:<reason class>` (contract K20).
    Process,
}

impl Kind {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "syscall" => Some(Self::Syscall),
            "option" => Some(Self::Option),
            "path" => Some(Self::Path),
            "fault" => Some(Self::Fault),
            "process" => Some(Self::Process),
            _ => None,
        }
    }
}

/// One parsed gap line. The strings borrow from the input line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GapLine<'a> {
    /// Category of the refused request.
    pub kind: Kind,
    /// Call name or number, option triple, or path.
    pub name: &'a str,
    /// The errno name HATOS returned, such as `ENOSYS`.
    pub result: &'a str,
    /// Process that made the request.
    pub pid: u32,
    /// Short process name.
    pub comm: &'a str,
    /// Final count printed at process exit, when present.
    pub count: Option<u64>,
}

/// A line that starts with the gap prefix but does not match the grammar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GapLineError {
    /// The field that failed, or `"fields"` when the field count is wrong.
    pub field: &'static str,
}

impl fmt::Display for GapLineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "malformed gap line: field `{}`", self.field)
    }
}

impl std::error::Error for GapLineError {}

const FIELDS: [&str; 5] = ["kind", "name", "result", "pid", "comm"];

/// Parse one serial-log line.
///
/// Returns `Ok(None)` for lines that are not gap lines, so a whole log can be scanned.
/// A trailing carriage return or newline is ignored.
///
/// # Errors
///
/// Returns [`GapLineError`] naming the field when a line starts with [`PREFIX`] but a
/// field is missing, out of order, or outside the grammar.
pub fn parse_line(line: &str) -> Result<Option<GapLine<'_>>, GapLineError> {
    let Some(rest) = line.trim_end_matches(['\r', '\n']).strip_prefix(PREFIX) else {
        return Ok(None);
    };
    let tokens: Vec<&str> = rest.split(' ').collect();
    if tokens.len() != FIELDS.len() && tokens.len() != FIELDS.len() + 1 {
        return Err(GapLineError { field: "fields" });
    }
    let mut keys: Vec<&'static str> = FIELDS.to_vec();
    if tokens.len() == FIELDS.len() + 1 {
        keys.push("count");
    }
    let mut values = Vec::with_capacity(keys.len());
    for (token, key) in tokens.iter().zip(keys) {
        let (name, value) = token.split_once('=').ok_or(GapLineError { field: key })?;
        if name != key {
            return Err(GapLineError { field: key });
        }
        values.push(value);
    }
    let kind = Kind::parse(values[0]).ok_or(GapLineError { field: "kind" })?;
    let name = values[1];
    if !is_graphic_word(name, NAME_MAX) {
        return Err(GapLineError { field: "name" });
    }
    if kind == Kind::Option && !is_option_triple(name) {
        return Err(GapLineError { field: "name" });
    }
    let result = values[2];
    if !is_errno(result) {
        return Err(GapLineError { field: "result" });
    }
    let pid = parse_decimal::<u32>(values[3]).ok_or(GapLineError { field: "pid" })?;
    let comm = values[4];
    if !is_graphic_word(comm, COMM_MAX) {
        return Err(GapLineError { field: "comm" });
    }
    let count = match values.get(5) {
        None => None,
        Some(value) => match parse_decimal::<u64>(value) {
            Some(count) if count >= 1 => Some(count),
            _ => return Err(GapLineError { field: "count" }),
        },
    };
    Ok(Some(GapLine {
        kind,
        name,
        result,
        pid,
        comm,
        count,
    }))
}

/// ASCII printable, no spaces, 1 to `max` bytes.
fn is_graphic_word(value: &str, max: usize) -> bool {
    (1..=max).contains(&value.len()) && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

fn is_errno(value: &str) -> bool {
    value.len() >= 2
        && value.starts_with('E')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

fn is_option_triple(value: &str) -> bool {
    let parts: Vec<&str> = value.split(':').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn parse_decimal<T: std::str::FromStr>(value: &str) -> Option<T> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_syscall_line() {
        let gap = parse_line("HATOS gap: kind=syscall name=318 result=ENOSYS pid=12 comm=firefox")
            .unwrap()
            .unwrap();
        assert_eq!(gap.kind, Kind::Syscall);
        assert_eq!(gap.name, "318");
        assert_eq!(gap.result, "ENOSYS");
        assert_eq!(gap.pid, 12);
        assert_eq!(gap.comm, "firefox");
        assert_eq!(gap.count, None);
    }

    #[test]
    fn parses_the_final_count_suffix() {
        let gap = parse_line("HATOS gap: kind=path name=/a result=ENOENT pid=1 comm=x count=7\n")
            .unwrap()
            .unwrap();
        assert_eq!(gap.count, Some(7));
        assert_eq!(gap.name, "/a");
    }

    #[test]
    fn ignores_lines_that_are_not_gap_lines() {
        assert_eq!(parse_line("kernel: something else"), Ok(None));
        assert_eq!(parse_line(""), Ok(None));
        assert_eq!(
            parse_line(
                "HATOS fault: pid=1 tid=1 comm=x signal=SIGSEGV cause=bad address address=0x0 pc=0x0"
            ),
            Ok(None)
        );
    }

    #[test]
    fn option_names_need_three_decimal_parts() {
        assert!(
            parse_line("HATOS gap: kind=option name=38:1:15 result=EINVAL pid=7 comm=x")
                .unwrap()
                .is_some()
        );
        for name in ["38:1", "38:1:x", "38::15", ":1:15"] {
            let line = format!("HATOS gap: kind=option name={name} result=EINVAL pid=7 comm=x");
            assert_eq!(
                parse_line(&line),
                Err(GapLineError { field: "name" }),
                "{name}"
            );
        }
    }

    #[test]
    fn rejects_each_malformed_field() {
        let cases = [
            (
                "HATOS gap: kind=bogus name=1 result=ENOSYS pid=1 comm=x",
                "kind",
            ),
            (
                "HATOS gap: kind=syscall name=1 result=enosys pid=1 comm=x",
                "result",
            ),
            (
                "HATOS gap: kind=syscall name=1 result=E pid=1 comm=x",
                "result",
            ),
            (
                "HATOS gap: kind=syscall name=1 result=ENOSYS pid=x comm=x",
                "pid",
            ),
            (
                "HATOS gap: kind=syscall name=1 result=ENOSYS pid=4294967296 comm=x",
                "pid",
            ),
            (
                "HATOS gap: kind=syscall name=1 result=ENOSYS pid=1 comm=sixteen-chars!!!",
                "comm",
            ),
            (
                "HATOS gap: kind=syscall name=1 result=ENOSYS pid=1 comm=",
                "comm",
            ),
            (
                "HATOS gap: kind=path name= result=ENOENT pid=1 comm=x",
                "name",
            ),
            (
                "HATOS gap: kind=syscall name=1 result=ENOSYS pid=1 comm=x count=0",
                "count",
            ),
            (
                "HATOS gap: kind=syscall name=1 result=ENOSYS pid=-1 comm=x",
                "pid",
            ),
            (
                "HATOS gap: kind=syscall name=1 result=ENOSYS comm=x pid=1",
                "pid",
            ),
            (
                "HATOS gap: kind=syscall name=1 result=ENOSYS pid=1 comm=x extra=1",
                "count",
            ),
            (
                "HATOS gap: kind=syscall name=1 result=ENOSYS pid=1 comm=x count=1 extra=1",
                "fields",
            ),
            (
                "HATOS gap: kind=syscall name=1 result=ENOSYS pid=1",
                "fields",
            ),
        ];
        for (line, field) in cases {
            assert_eq!(parse_line(line), Err(GapLineError { field }), "{line}");
        }
    }

    #[test]
    fn accepts_the_longest_process_name_and_the_largest_pid() {
        let line = "HATOS gap: kind=path name=/dev/shm/a=b result=ENOENT pid=4294967295 comm=fifteen-chars!!";
        let gap = parse_line(line).unwrap().unwrap();
        assert_eq!(gap.pid, u32::MAX);
        assert_eq!(gap.name, "/dev/shm/a=b");
        assert_eq!(gap.comm.len(), COMM_MAX);
    }

    #[test]
    fn carriage_return_is_not_part_of_the_last_field() {
        let gap =
            parse_line("HATOS gap: kind=fault name=11 result=EFAULT pid=9 comm=firefox-bin\r\n")
                .unwrap()
                .unwrap();
        assert_eq!(gap.comm, "firefox-bin");
    }

    /// The same cases the Python tests read, so the two parsers cannot drift apart.
    #[test]
    fn shared_fixture_cases_have_the_same_verdict() {
        let fixture = include_str!("../../../tests/fixtures/firefox_gap_lines.txt");
        let mut checked = 0;
        for line in fixture
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
        {
            let (verdict, text) = line.split_once(' ').expect("verdict and line");
            match verdict {
                "OK" => assert!(matches!(parse_line(text), Ok(Some(_))), "{text}"),
                "ERR" => assert!(parse_line(text).is_err(), "{text}"),
                "NONE" => assert_eq!(parse_line(text), Ok(None), "{text}"),
                other => panic!("unknown verdict {other}"),
            }
            checked += 1;
        }
        assert!(checked >= 20);
    }
}
