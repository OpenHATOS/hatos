//! US-layout key names to HID usage codes.

const SHIFT: u8 = 0x02;

const NAMED: &[(&str, u8, u8)] = &[
    ("enter", 0x28, 0),
    ("esc", 0x29, 0),
    ("backspace", 0x2A, 0),
    ("tab", 0x2B, 0),
    ("space", 0x2C, 0),
    ("right", 0x4F, 0),
    ("left", 0x50, 0),
    ("down", 0x51, 0),
    ("up", 0x52, 0),
    ("capslock", 0x39, 0),
    ("numlock", 0x53, 0),
    ("scrolllock", 0x47, 0),
    ("ctrl", 0, 0x01),
    ("shift", 0, 0x02),
    ("alt", 0, 0x04),
    ("gui", 0, 0x08),
];

/// Usage and modifier bits for one printable ASCII character (US layout).
#[must_use]
pub fn char_key(c: char) -> Option<(u8, u8)> {
    let plain = |u: u8| Some((u, 0));
    let shifted = |u: u8| Some((u, SHIFT));
    match c {
        'a'..='z' => plain(0x04 + (c as u8 - b'a')),
        'A'..='Z' => shifted(0x04 + (c as u8 - b'A')),
        '1'..='9' => plain(0x1E + (c as u8 - b'1')),
        '0' => plain(0x27),
        '!' => shifted(0x1E),
        '@' => shifted(0x1F),
        '#' => shifted(0x20),
        '$' => shifted(0x21),
        '%' => shifted(0x22),
        '^' => shifted(0x23),
        '&' => shifted(0x24),
        '*' => shifted(0x25),
        '(' => shifted(0x26),
        ')' => shifted(0x27),
        '\n' => plain(0x28),
        '\t' => plain(0x2B),
        ' ' => plain(0x2C),
        '-' => plain(0x2D),
        '_' => shifted(0x2D),
        '=' => plain(0x2E),
        '+' => shifted(0x2E),
        '[' => plain(0x2F),
        '{' => shifted(0x2F),
        ']' => plain(0x30),
        '}' => shifted(0x30),
        '\\' => plain(0x31),
        '|' => shifted(0x31),
        ';' => plain(0x33),
        ':' => shifted(0x33),
        '\'' => plain(0x34),
        '"' => shifted(0x34),
        '`' => plain(0x35),
        '~' => shifted(0x35),
        ',' => plain(0x36),
        '<' => shifted(0x36),
        '.' => plain(0x37),
        '>' => shifted(0x37),
        '/' => plain(0x38),
        '?' => shifted(0x38),
        _ => None,
    }
}

/// Usage and modifier bits for a key name or a single character.
///
/// Modifier-only names return usage 0 with the modifier bit set.
#[must_use]
pub fn keycode(name: &str) -> Option<(u8, u8)> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return char_key(c);
    }
    for (n, usage, modifier) in NAMED {
        if name.eq_ignore_ascii_case(n) {
            return Some((*usage, *modifier));
        }
    }
    let digits = name.strip_prefix(['f', 'F'])?;
    match digits.parse::<u8>() {
        Ok(n @ 1..=12) => Some((0x3A + (n - 1), 0)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_and_shift() {
        assert_eq!(char_key('a'), Some((0x04, 0)));
        assert_eq!(char_key('A'), Some((0x04, 0x02)));
        assert_eq!(char_key('z'), Some((0x1D, 0)));
    }

    #[test]
    fn digits_and_shifted_symbols() {
        assert_eq!(char_key('1'), Some((0x1E, 0)));
        assert_eq!(char_key('0'), Some((0x27, 0)));
        assert_eq!(char_key('!'), Some((0x1E, 0x02)));
        assert_eq!(char_key('?'), Some((0x38, 0x02)));
        assert_eq!(char_key(' '), Some((0x2C, 0)));
        assert_eq!(char_key('\n'), Some((0x28, 0)));
    }

    #[test]
    fn non_ascii_is_unmapped() {
        assert_eq!(char_key('é'), None);
        assert_eq!(char_key('\u{7f}'), None);
    }

    #[test]
    fn named_keys() {
        assert_eq!(keycode("enter"), Some((0x28, 0)));
        assert_eq!(keycode("ESC"), Some((0x29, 0)));
        assert_eq!(keycode("f1"), Some((0x3A, 0)));
        assert_eq!(keycode("f12"), Some((0x45, 0)));
        assert_eq!(keycode("right"), Some((0x4F, 0)));
        assert_eq!(keycode("ctrl"), Some((0, 0x01)));
        assert_eq!(keycode("shift"), Some((0, 0x02)));
        assert_eq!(keycode("alt"), Some((0, 0x04)));
        assert_eq!(keycode("gui"), Some((0, 0x08)));
        assert_eq!(keycode("capslock"), Some((0x39, 0)));
        assert_eq!(keycode("numlock"), Some((0x53, 0)));
        assert_eq!(keycode("scrolllock"), Some((0x47, 0)));
    }

    #[test]
    fn single_characters_use_char_key_and_unknown_names_fail() {
        assert_eq!(keycode("A"), Some((0x04, 0x02)));
        assert_eq!(keycode("f13"), None);
        assert_eq!(keycode("nonsense"), None);
    }
}
