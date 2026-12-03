//! UART command parser.
//!
//! One command per line. Command names are case-insensitive; arguments are
//! whitespace separated, except `TYPE`, which keeps the rest of the line.

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

/// A parsed command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command<'a> {
    Ping,
    Status,
    Release,
    Key(&'a str),
    Down(&'a str),
    Up(&'a str),
    Type(&'a str),
    Mouse { dx: i32, dy: i32 },
    Click(Button),
}

/// Why a line failed to parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    Empty,
    Unknown,
    MissingArgument,
    BadNumber,
    BadButton,
}

impl ParseError {
    /// The text sent after `ERR `.
    #[must_use]
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Unknown => "unknown command",
            Self::MissingArgument => "missing argument",
            Self::BadNumber => "bad number",
            Self::BadButton => "bad button",
        }
    }
}

/// Parse one command line.
///
/// # Errors
///
/// Returns a [`ParseError`] describing why the line is not a valid command.
pub fn parse(line: &str) -> Result<Command<'_>, ParseError> {
    // Only the line ending is stripped here: `TYPE` keeps the spaces after its
    // single separator so text with leading or trailing spaces can be typed.
    let line = line.trim_end_matches(['\r', '\n']).trim_start();
    if line.trim().is_empty() {
        return Err(ParseError::Empty);
    }
    let (name, raw_rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let rest = raw_rest.trim();
    let arg = |rest: &'_ str| -> Result<(), ParseError> {
        if rest.is_empty() {
            Err(ParseError::MissingArgument)
        } else {
            Ok(())
        }
    };
    if name.eq_ignore_ascii_case("PING") {
        Ok(Command::Ping)
    } else if name.eq_ignore_ascii_case("STATUS") {
        Ok(Command::Status)
    } else if name.eq_ignore_ascii_case("RELEASE") {
        Ok(Command::Release)
    } else if name.eq_ignore_ascii_case("TYPE") {
        arg(raw_rest)?;
        Ok(Command::Type(raw_rest))
    } else if name.eq_ignore_ascii_case("KEY") {
        arg(rest)?;
        Ok(Command::Key(first_word(rest)))
    } else if name.eq_ignore_ascii_case("DOWN") {
        arg(rest)?;
        Ok(Command::Down(first_word(rest)))
    } else if name.eq_ignore_ascii_case("UP") {
        arg(rest)?;
        Ok(Command::Up(first_word(rest)))
    } else if name.eq_ignore_ascii_case("MOUSE") {
        let mut it = rest.split_whitespace();
        let (Some(dx), Some(dy)) = (it.next(), it.next()) else {
            return Err(ParseError::MissingArgument);
        };
        let dx = motion(dx)?;
        let dy = motion(dy)?;
        Ok(Command::Mouse { dx, dy })
    } else if name.eq_ignore_ascii_case("CLICK") {
        arg(rest)?;
        let b = first_word(rest);
        if b.eq_ignore_ascii_case("left") {
            Ok(Command::Click(Button::Left))
        } else if b.eq_ignore_ascii_case("right") {
            Ok(Command::Click(Button::Right))
        } else if b.eq_ignore_ascii_case("middle") {
            Ok(Command::Click(Button::Middle))
        } else {
            Err(ParseError::BadButton)
        }
    } else {
        Err(ParseError::Unknown)
    }
}

/// Largest accepted mouse delta per axis. Each 127 units cost one USB report
/// (about 10 ms), so this bounds one command to a few seconds.
pub const MAX_MOTION: i32 = 32_767;

fn motion(s: &str) -> Result<i32, ParseError> {
    let v: i32 = s.parse().map_err(|_| ParseError::BadNumber)?;
    if v.unsigned_abs() > MAX_MOTION.unsigned_abs() {
        Err(ParseError::BadNumber)
    } else {
        Ok(v)
    }
}

fn first_word(s: &str) -> &str {
    s.split_whitespace().next().unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ping() {
        assert_eq!(parse("PING"), Ok(Command::Ping));
    }

    #[test]
    fn trims_whitespace_and_carriage_return() {
        assert_eq!(parse("  KEY   a \r"), Ok(Command::Key("a")));
    }

    #[test]
    fn type_keeps_rest_of_line_verbatim() {
        assert_eq!(parse("TYPE hello world"), Ok(Command::Type("hello world")));
    }

    #[test]
    fn type_keeps_leading_and_trailing_spaces() {
        assert_eq!(parse("TYPE hello "), Ok(Command::Type("hello ")));
        assert_eq!(parse("TYPE  indented"), Ok(Command::Type(" indented")));
        assert_eq!(parse("TYPE hello \r"), Ok(Command::Type("hello ")));
        assert_eq!(parse("TYPE  "), Ok(Command::Type(" ")));
        assert_eq!(parse("TYPE "), Err(ParseError::MissingArgument));
    }

    #[test]
    fn parses_mouse_deltas() {
        assert_eq!(parse("MOUSE 10 -5"), Ok(Command::Mouse { dx: 10, dy: -5 }));
    }

    #[test]
    fn mouse_delta_is_bounded_so_a_command_cannot_block_for_hours() {
        assert_eq!(
            parse("MOUSE 32767 -32767"),
            Ok(Command::Mouse {
                dx: 32767,
                dy: -32767
            })
        );
        assert_eq!(parse("MOUSE 32768 0"), Err(ParseError::BadNumber));
        assert_eq!(parse("MOUSE 0 -32768"), Err(ParseError::BadNumber));
        assert_eq!(parse("MOUSE 2147483647 0"), Err(ParseError::BadNumber));
        assert_eq!(parse("MOUSE -2147483648 0"), Err(ParseError::BadNumber));
    }

    #[test]
    fn parses_click_button() {
        assert_eq!(parse("CLICK left"), Ok(Command::Click(Button::Left)));
        assert_eq!(parse("CLICK right"), Ok(Command::Click(Button::Right)));
        assert_eq!(parse("CLICK middle"), Ok(Command::Click(Button::Middle)));
    }

    #[test]
    fn empty_and_blank_lines_are_empty() {
        assert_eq!(parse(""), Err(ParseError::Empty));
        assert_eq!(parse(" \t\r"), Err(ParseError::Empty));
    }

    #[test]
    fn missing_argument() {
        assert_eq!(parse("KEY"), Err(ParseError::MissingArgument));
        assert_eq!(parse("TYPE"), Err(ParseError::MissingArgument));
        assert_eq!(parse("MOUSE 1"), Err(ParseError::MissingArgument));
    }

    #[test]
    fn bad_number_and_bad_button() {
        assert_eq!(parse("MOUSE x 1"), Err(ParseError::BadNumber));
        assert_eq!(parse("CLICK up"), Err(ParseError::BadButton));
    }

    #[test]
    fn unknown_command_and_case_insensitive() {
        assert_eq!(parse("FOO"), Err(ParseError::Unknown));
        assert_eq!(parse("ping"), Ok(Command::Ping));
        assert_eq!(parse("Release"), Ok(Command::Release));
    }

    #[test]
    fn error_reasons() {
        assert_eq!(ParseError::Unknown.reason(), "unknown command");
        assert_eq!(ParseError::MissingArgument.reason(), "missing argument");
        assert_eq!(ParseError::BadNumber.reason(), "bad number");
        assert_eq!(ParseError::BadButton.reason(), "bad button");
        assert_eq!(ParseError::Empty.reason(), "empty");
    }
}
