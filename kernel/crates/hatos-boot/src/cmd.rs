//! U-Boot-style interactive command parser, tokenizer, and variable expansion.
//!
//! Supports `;`-separated command lists, single/double quotes, `$var` and
//! `${var}` expansion against an [`EnvStore`], and dispatch metadata for
//! built-in U-Boot commands.

use crate::env::EnvStore;

/// Maximum number of tokens in a single command invocation.
pub const MAX_ARGS: usize = 16;
/// Maximum length of a single expanded command buffer.
pub const MAX_LINE_LEN: usize = 512;

/// Built-in commands planned and implemented in `hatos-boot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinCmd {
    /// Print available commands and usage.
    Help,
    /// Print bootloader version banner.
    Version,
    /// Print board information (DTB model, memory regions, peripherals).
    Bdinfo,
    /// Print one or all environment variables.
    Printenv,
    /// Set or delete an environment variable.
    Setenv,
    /// Persist environment to redundant MMC storage.
    Saveenv,
    /// Execute a command stored in an environment variable (`run <var>`).
    Run,
    /// Run the default boot sequence (`bootcmd`).
    Boot,
    /// Boot an ARM64 Linux `Image` (`booti <kernel_addr> <initrd_addr|-> <fdt_addr>`).
    Booti,
    /// Verify and boot a FIT (`.itb`) container (`bootm <fit_addr> [config]`).
    Bootm,
    /// Jump directly to a raw binary address (`go <addr>`).
    Go,
    /// Hardware watchdog control (`wdt start <ms> | stop | expire`).
    Wdt,
    /// MMC / SD block device inspection (`mmc info | read | write | part`).
    Mmc,
    /// Load a file from an ext4 partition (`ext4load <iface> <dev:part> <addr> <path>`).
    Ext4Load,
    /// Load a file from a FAT32 partition (`fatload <iface> <dev:part> <addr> <path>`).
    FatLoad,
    /// Inspect or patch a Flattened Device Tree (`fdt addr | set | print`).
    Fdt,
    /// Display memory words (`md[.b|.w|.l|.q] <addr> [count]`).
    Md,
    /// Write memory words (`mw[.b|.w|.l|.q] <addr> <val> [count]`).
    Mw,
    /// Load a binary over PL011 UART using the `HBT1` framed CRC32 protocol (`loadhbt`).
    Loadhbt,
    /// Reset the board via BCM2837 PM watchdog.
    Reset,
}

impl BuiltinCmd {
    /// Resolve a command name to a [`BuiltinCmd`].
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "help" | "?" => Some(Self::Help),
            "version" => Some(Self::Version),
            "bdinfo" => Some(Self::Bdinfo),
            "printenv" => Some(Self::Printenv),
            "setenv" => Some(Self::Setenv),
            "saveenv" => Some(Self::Saveenv),
            "run" => Some(Self::Run),
            "boot" => Some(Self::Boot),
            "booti" => Some(Self::Booti),
            "bootm" => Some(Self::Bootm),
            "go" => Some(Self::Go),
            "wdt" => Some(Self::Wdt),
            "mmc" => Some(Self::Mmc),
            "ext4load" => Some(Self::Ext4Load),
            "fatload" => Some(Self::FatLoad),
            "fdt" => Some(Self::Fdt),
            "md" | "md.b" | "md.w" | "md.l" | "md.q" => Some(Self::Md),
            "mw" | "mw.b" | "mw.w" | "mw.l" | "mw.q" => Some(Self::Mw),
            "loadhbt" => Some(Self::Loadhbt),
            "reset" => Some(Self::Reset),
            _ => None,
        }
    }

    /// Short one-line help text for `help`.
    #[must_use]
    pub const fn summary(self) -> &'static str {
        match self {
            Self::Help => "help      - print command list",
            Self::Version => "version   - print bootloader version",
            Self::Bdinfo => "bdinfo    - print board and DTB info",
            Self::Printenv => "printenv  - print environment variables",
            Self::Setenv => "setenv    - set or delete an environment variable",
            Self::Saveenv => "saveenv   - save environment to redundant MMC storage",
            Self::Run => "run       - execute commands in an environment variable",
            Self::Boot => "boot      - run default boot sequence (bootcmd)",
            Self::Booti => "booti     - boot ARM64 Image from memory",
            Self::Bootm => "bootm     - verify and boot FIT (.itb) image from memory",
            Self::Go => "go        - jump to raw address in memory",
            Self::Wdt => "wdt       - control BCM2837 hardware watchdog",
            Self::Mmc => "mmc       - SD/MMC block device inspection and I/O",
            Self::Ext4Load => "ext4load  - load binary file from an ext4 partition",
            Self::FatLoad => "fatload   - load binary file from a FAT32 partition",
            Self::Fdt => "fdt       - inspect or patch Flattened Device Tree",
            Self::Md => "md        - memory display",
            Self::Mw => "mw        - memory write",
            Self::Loadhbt => "loadhbt   - receive HBT1 CRC32 binary over PL011 UART",
            Self::Reset => "reset     - reset the CPU via PM watchdog",
        }
    }
}

/// Errors returned during command parsing or variable expansion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    /// Expanded line exceeded [`MAX_LINE_LEN`].
    LineTooLong,
    /// More than [`MAX_ARGS`] tokens in a single command.
    TooManyArgs,
    /// Unterminated single or double quote.
    UnterminatedQuote,
    /// Unterminated `${...}` variable reference.
    UnterminatedVar,
}

/// Expand `$var` and `${var}` references (respecting single quotes) into `out`.
///
/// Returns the expanded UTF-8 slice. Undefined variables expand to empty string,
/// matching U-Boot's hush/CLI behavior.
///
/// # Errors
///
/// Returns [`ParseError::LineTooLong`] or [`ParseError::UnterminatedVar`].
pub fn expand_vars<'a>(
    input: &str,
    env: &EnvStore,
    out: &'a mut [u8; MAX_LINE_LEN],
) -> Result<&'a str, ParseError> {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut pos = 0;
    let mut in_single = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' {
            in_single = !in_single;
            push_byte(out, &mut pos, b)?;
            i += 1;
            continue;
        }
        if !in_single && b == b'$' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'{' {
                let start = i + 2;
                let close = bytes[start..]
                    .iter()
                    .position(|&c| c == b'}')
                    .ok_or(ParseError::UnterminatedVar)?;
                let name = &input[start..start + close];
                if let Some(val) = env.get(name) {
                    push_bytes(out, &mut pos, val.as_bytes())?;
                }
                i = start + close + 1;
                continue;
            }
            if is_var_char(bytes[i + 1]) {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && is_var_char(bytes[end]) {
                    end += 1;
                }
                let name = &input[start..end];
                if let Some(val) = env.get(name) {
                    push_bytes(out, &mut pos, val.as_bytes())?;
                }
                i = end;
                continue;
            }
        }
        push_byte(out, &mut pos, b)?;
        i += 1;
    }

    Ok(core::str::from_utf8(&out[..pos]).unwrap_or(""))
}

/// Split a single command (already separated on `;`) into argument slices.
///
/// # Errors
///
/// Returns [`ParseError::UnterminatedQuote`] or [`ParseError::TooManyArgs`].
pub fn tokenize<'a>(line: &'a str, out: &mut [&'a str; MAX_ARGS]) -> Result<usize, ParseError> {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut argc = 0;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if argc >= MAX_ARGS {
            return Err(ParseError::TooManyArgs);
        }

        if bytes[i] == b'\'' || bytes[i] == b'"' {
            let quote = bytes[i];
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(ParseError::UnterminatedQuote);
            }
            out[argc] = &line[start..i];
            argc += 1;
            i += 1;
        } else {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            out[argc] = &line[start..i];
            argc += 1;
        }
    }

    Ok(argc)
}

/// Split a command list on top-level `;` separators (ignoring `;` inside quotes).
pub fn split_statements<'a>(line: &'a str, out: &mut [&'a str; MAX_ARGS]) -> usize {
    let bytes = line.as_bytes();
    let mut count = 0;
    let mut start = 0;
    let mut quote: Option<u8> = None;

    for (i, &b) in bytes.iter().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            None if b == b'\'' || b == b'"' => quote = Some(b),
            None if b == b';' => {
                let part = line[start..i].trim();
                if !part.is_empty() && count < MAX_ARGS {
                    out[count] = part;
                    count += 1;
                }
                start = i + 1;
            }
            Some(_) | None => {}
        }
    }

    let tail = line[start..].trim();
    if !tail.is_empty() && count < MAX_ARGS {
        out[count] = tail;
        count += 1;
    }
    count
}

/// Parse a hexadecimal (with optional `0x` prefix) or decimal `u64` address/value.
#[must_use]
pub fn parse_hex_or_dec(text: &str) -> Option<u64> {
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        text.parse::<u64>().ok()
    }
}

const fn is_var_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn push_byte(out: &mut [u8; MAX_LINE_LEN], pos: &mut usize, b: u8) -> Result<(), ParseError> {
    if *pos >= MAX_LINE_LEN {
        return Err(ParseError::LineTooLong);
    }
    out[*pos] = b;
    *pos += 1;
    Ok(())
}

fn push_bytes(out: &mut [u8; MAX_LINE_LEN], pos: &mut usize, src: &[u8]) -> Result<(), ParseError> {
    if *pos + src.len() > MAX_LINE_LEN {
        return Err(ParseError::LineTooLong);
    }
    out[*pos..*pos + src.len()].copy_from_slice(src);
    *pos += src.len();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_vars_and_preserves_single_quotes() {
        let mut env = EnvStore::new();
        env.set("kernel_addr_r", "0x00080000").expect("set");
        env.set("slot", "2").expect("set");

        let mut buf = [0u8; MAX_LINE_LEN];
        let expanded = expand_vars(
            "ext4load mmc 0:${slot} $kernel_addr_r /boot/Image '$slot'",
            &env,
            &mut buf,
        )
        .expect("expand");
        assert_eq!(expanded, "ext4load mmc 0:2 0x00080000 /boot/Image '$slot'");
    }

    #[test]
    fn splits_semicolon_statements_respecting_quotes() {
        let mut stmts = [""; MAX_ARGS];
        let n = split_statements(
            "setenv bootargs 'console=ttyAMA0;quiet'; wdt start 9000; booti 0x80000 - 0x2600000",
            &mut stmts,
        );
        assert_eq!(n, 3);
        assert_eq!(stmts[0], "setenv bootargs 'console=ttyAMA0;quiet'");
        assert_eq!(stmts[1], "wdt start 9000");
        assert_eq!(stmts[2], "booti 0x80000 - 0x2600000");
    }

    #[test]
    fn tokenizes_arguments_and_parses_builtins() {
        let mut args = [""; MAX_ARGS];
        let count = tokenize(
            "setenv bootargs \"console=ttyAMA0,115200 rdinit=/init\"",
            &mut args,
        )
        .expect("tokenize");
        assert_eq!(count, 3);
        assert_eq!(BuiltinCmd::parse(args[0]), Some(BuiltinCmd::Setenv));
        assert_eq!(args[1], "bootargs");
        assert_eq!(args[2], "console=ttyAMA0,115200 rdinit=/init");
        assert_eq!(parse_hex_or_dec("0x00080000"), Some(0x80000));
        assert_eq!(parse_hex_or_dec("9000"), Some(9000));
    }
}
