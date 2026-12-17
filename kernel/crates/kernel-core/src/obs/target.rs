//! Panic-report destination: where the kernel sends its panic record.
//!
//! A [`PanicTarget`] is an IPv4 address and UDP port. It can come from three
//! sources, tried in this order by [`resolve`]: the kernel command line
//! ([`from_cmdline`]), a config file on the persistent disk ([`from_file`]),
//! and a DHCP option ([`from_dhcp_option`], option [`DHCP_OPTION`]).
//! Parsing never allocates. `0.0.0.0`, `255.255.255.255` and port 0 are
//! rejected because they are not valid destinations.
//!
//! [`TargetSources`] keeps the latest value of each source in its own atomic
//! word, so one source can change (a DHCP renewal, a write to
//! `/proc/hatos/panic-target`) without losing the others, and
//! [`TargetSources::effective`] always applies [`resolve`]'s precedence.

use core::sync::atomic::{AtomicU64, Ordering};

/// Private-use DHCP option that carries the panic target as 4 bytes of IPv4
/// address followed by a big-endian 2-byte port.
pub const DHCP_OPTION: u8 = 224;

/// IPv4 address and UDP port that receive panic records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanicTarget {
    /// IPv4 address, most significant octet first.
    pub ip: [u8; 4],
    /// UDP port, never 0.
    pub port: u16,
}

impl PanicTarget {
    /// Build a target, rejecting unusable addresses and port 0.
    fn new(ip: [u8; 4], port: u16) -> Option<Self> {
        if port == 0 || ip == [0; 4] || ip == [255; 4] {
            None
        } else {
            Some(Self { ip, port })
        }
    }
}

fn parse_octet(s: &str) -> Option<u8> {
    if s.is_empty() || s.len() > 3 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if s.len() > 1 && s.starts_with('0') {
        return None;
    }
    s.parse().ok()
}

fn parse_ip(s: &str) -> Option<[u8; 4]> {
    let mut parts = s.split('.');
    let mut ip = [0u8; 4];
    for octet in &mut ip {
        *octet = parse_octet(parts.next()?)?;
    }
    parts.next().is_none().then_some(ip)
}

/// A decimal port, 1 to 65535 after [`PanicTarget::new`]. Only ASCII digits
/// are accepted (no sign, no spaces); leading zeros are accepted, so `080`
/// is port 80.
fn parse_port(s: &str) -> Option<u16> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn parse_ip_port(s: &str) -> Option<PanicTarget> {
    let (ip, port) = s.split_once(':')?;
    PanicTarget::new(parse_ip(ip)?, parse_port(port)?)
}

/// Read `hatos.panic=IP:PORT` from a kernel command line.
///
/// Arguments are whitespace separated. If the option appears more than once,
/// the last valid occurrence wins; invalid occurrences are ignored.
///
/// ```
/// use kernel_core::obs::target::{from_cmdline, PanicTarget};
/// let t = from_cmdline("console=ttyAMA0 hatos.panic=192.168.1.199:6600");
/// assert_eq!(t, Some(PanicTarget { ip: [192, 168, 1, 199], port: 6600 }));
/// ```
#[must_use]
pub fn from_cmdline(cmdline: &str) -> Option<PanicTarget> {
    cmdline
        .split_whitespace()
        .rev()
        .find_map(|arg| parse_ip_port(arg.strip_prefix("hatos.panic=")?))
}

/// Read a target from config file text with `ip=a.b.c.d` and `port=N` lines.
///
/// `#` starts a comment, either on its own line or after a value. Whitespace
/// around keys and values is trimmed, unknown keys are ignored, and a repeated
/// key takes its last valid value (an invalid repeat does not erase an
/// earlier valid one). Both keys are required.
#[must_use]
pub fn from_file(text: &str) -> Option<PanicTarget> {
    let mut ip = None;
    let mut port = None;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("");
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "ip" => ip = parse_ip(value).or(ip),
            "port" => port = parse_port(value).or(port),
            _ => {}
        }
    }
    PanicTarget::new(ip?, port?)
}

/// Read a target from the value of DHCP option [`DHCP_OPTION`]: exactly 6
/// bytes, IPv4 address then big-endian port.
#[must_use]
pub fn from_dhcp_option(data: &[u8]) -> Option<PanicTarget> {
    let &[a, b, c, d, hi, lo] = data else {
        return None;
    };
    PanicTarget::new([a, b, c, d], u16::from_be_bytes([hi, lo]))
}

/// Marks a packed word as holding a target (no target uses bit 63).
const VALID: u64 = 1 << 63;

/// Pack a target into one atomic word: valid bit, IPv4 address, port.
pub(crate) fn pack_target(t: PanicTarget) -> u64 {
    VALID | (u64::from(u32::from_be_bytes(t.ip)) << 16) | u64::from(t.port)
}

/// Unpack a word from [`pack_target`]; `None` if it holds no target.
pub(crate) fn unpack_target(word: u64) -> Option<PanicTarget> {
    let b = word.to_be_bytes();
    (word & VALID != 0).then(|| PanicTarget {
        ip: [b[2], b[3], b[4], b[5]],
        port: u16::from_be_bytes([b[6], b[7]]),
    })
}

/// Where a panic target came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// `hatos.panic=IP:PORT` on the kernel command line.
    Cmdline,
    /// `/etc/hatos/panic-target`, written to `/proc/hatos/panic-target`.
    File,
    /// DHCP option [`DHCP_OPTION`] in the last lease.
    Dhcp,
}

impl Source {
    /// Lower-case name, as written in log lines.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cmdline => "cmdline",
            Self::File => "file",
            Self::Dhcp => "dhcp",
        }
    }
}

/// The latest target from each [`Source`], one lock-free word each.
pub struct TargetSources {
    cmdline: AtomicU64,
    file: AtomicU64,
    dhcp: AtomicU64,
}

impl Default for TargetSources {
    fn default() -> Self {
        Self::new()
    }
}

impl TargetSources {
    /// No target from any source.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            cmdline: AtomicU64::new(0),
            file: AtomicU64::new(0),
            dhcp: AtomicU64::new(0),
        }
    }

    fn word(&self, source: Source) -> &AtomicU64 {
        match source {
            Source::Cmdline => &self.cmdline,
            Source::File => &self.file,
            Source::Dhcp => &self.dhcp,
        }
    }

    /// Replace the value of one source (`None` forgets it).
    pub fn set(&self, source: Source, target: Option<PanicTarget>) {
        self.word(source)
            .store(target.map_or(0, pack_target), Ordering::Release);
    }

    /// The current value of one source.
    #[must_use]
    pub fn get(&self, source: Source) -> Option<PanicTarget> {
        unpack_target(self.word(source).load(Ordering::Acquire))
    }

    /// The target to use: [`resolve`] over the three sources.
    #[must_use]
    pub fn effective(&self) -> Option<PanicTarget> {
        self.effective_source().map(|(target, _)| target)
    }

    /// The target to use and the source it came from ([`PRECEDENCE`]).
    #[must_use]
    pub fn effective_source(&self) -> Option<(PanicTarget, Source)> {
        PRECEDENCE
            .into_iter()
            .find_map(|source| self.get(source).map(|target| (target, source)))
    }
}

/// The order in which sources are tried; the first present one is used.
pub const PRECEDENCE: [Source; 3] = [Source::Cmdline, Source::File, Source::Dhcp];

/// Pick the first present target in [`PRECEDENCE`] order: command line,
/// then file, then DHCP.
#[must_use]
pub fn resolve(
    cmdline: Option<PanicTarget>,
    file: Option<PanicTarget>,
    dhcp: Option<PanicTarget>,
) -> Option<PanicTarget> {
    PRECEDENCE.into_iter().find_map(|source| match source {
        Source::Cmdline => cmdline,
        Source::File => file,
        Source::Dhcp => dhcp,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(ip: [u8; 4], port: u16) -> PanicTarget {
        PanicTarget { ip, port }
    }

    #[test]
    fn cmdline_parses_ip_port() {
        assert_eq!(
            from_cmdline("quiet hatos.panic=192.168.1.199:6600 x=y"),
            Some(t([192, 168, 1, 199], 6600))
        );
        assert_eq!(
            from_cmdline("hatos.panic=1.1.1.1:1 hatos.panic=10.0.0.2:9"),
            Some(t([10, 0, 0, 2], 9))
        );
        assert_eq!(
            from_cmdline("hatos.panic=10.0.0.2:9 hatos.panic=bad"),
            Some(t([10, 0, 0, 2], 9))
        );
        assert_eq!(from_cmdline("quiet"), None);
    }

    #[test]
    fn cmdline_rejects_port_zero_and_bad_octets() {
        for bad in [
            "hatos.panic=1.2.3.4:0",
            "hatos.panic=1.2.3.4:65536",
            "hatos.panic=1.2.3.256:80",
            "hatos.panic=1.2.3:80",
            "hatos.panic=1.2.3.4.5:80",
            "hatos.panic=1.2.3.04:80",
            "hatos.panic=+1.2.3.4:80",
            "hatos.panic=1..3.4:80",
            "hatos.panic=0.0.0.0:80",
            "hatos.panic=255.255.255.255:80",
            "hatos.panic=1.2.3.4",
            "hatos.panic=1.2.3.4:",
            "hatos.panic=1.2.3.4:+80",
            "hatos.panic=1.2.3.4:-80",
            "hatos.panic=1.2.3.4: 80",
        ] {
            assert_eq!(from_cmdline(bad), None, "{bad}");
        }
    }

    #[test]
    fn file_ignores_comments_and_unknown_keys() {
        let text = "# panic\nfoo = bar\n ip = 10.1.2.3  # collector\nport=6600\nip=10.1.2.4\n";
        assert_eq!(from_file(text), Some(t([10, 1, 2, 4], 6600)));
        assert_eq!(from_file("ip=10.1.2.3\n"), None);
        assert_eq!(from_file("port=80\n"), None);
        assert_eq!(from_file("ip=10.1.2.3\nport=0\n"), None);
        assert_eq!(from_file("# ip=10.1.2.3\nport=80\n"), None);
    }

    #[test]
    fn file_invalid_repeat_keeps_the_earlier_valid_value() {
        let text = "ip=10.1.2.3\nport=6600\nip=garbage\nport=0x10\n";
        assert_eq!(from_file(text), Some(t([10, 1, 2, 3], 6600)));
        // A later valid value still wins.
        assert_eq!(
            from_file("ip=10.1.2.3\nip=bad\nip=10.1.2.9\nport=1\n"),
            Some(t([10, 1, 2, 9], 1))
        );
    }

    #[test]
    fn from_file_agrees_with_the_shared_cases() {
        // Shared with hatos-obsd's parser (`parse_panic_target`).
        let cases = include_str!("../../../../../tests/fixtures/panic-target-cases.txt");
        let mut checked = 0;
        for case in cases.split("\n== ").skip(1) {
            let (expected, text) = case.split_once('\n').unwrap_or((case, ""));
            let want = (expected != "none").then(|| {
                from_cmdline(&std::format!("hatos.panic={expected}"))
                    .expect("valid expected target")
            });
            assert_eq!(from_file(text), want, "case {expected}:\n{text}");
            checked += 1;
        }
        assert!(checked >= 10, "only {checked} cases");
    }

    #[test]
    fn ports_accept_leading_zeros_only_as_digits() {
        assert_eq!(
            from_cmdline("hatos.panic=1.2.3.4:080"),
            Some(t([1, 2, 3, 4], 80))
        );
        assert_eq!(from_file("ip=1.2.3.4\nport=+80\n"), None);
    }

    #[test]
    fn dhcp_option_needs_exactly_six_bytes() {
        assert_eq!(
            from_dhcp_option(&[192, 168, 1, 199, 0x19, 0xC8]),
            Some(t([192, 168, 1, 199], 6600))
        );
        assert_eq!(from_dhcp_option(&[1, 2, 3, 4, 0, 80, 0]), None);
        assert_eq!(from_dhcp_option(&[1, 2, 3, 4, 0]), None);
        assert_eq!(from_dhcp_option(&[1, 2, 3, 4, 0, 0]), None);
        assert_eq!(from_dhcp_option(&[]), None);
    }

    #[test]
    fn precedence_cmdline_then_file_then_dhcp() {
        let (a, b, c) = (t([1, 1, 1, 1], 1), t([2, 2, 2, 2], 2), t([3, 3, 3, 3], 3));
        assert_eq!(resolve(Some(a), Some(b), Some(c)), Some(a));
        assert_eq!(resolve(None, Some(b), Some(c)), Some(b));
        assert_eq!(resolve(None, None, Some(c)), Some(c));
        assert_eq!(resolve(Some(a), None, Some(c)), Some(a));
    }

    #[test]
    fn resolve_none_when_all_absent() {
        assert_eq!(resolve(None, None, None), None);
    }

    #[test]
    fn sources_keep_each_value_and_apply_precedence() {
        let (a, b, c) = (t([1, 1, 1, 1], 1), t([2, 2, 2, 2], 2), t([3, 3, 3, 3], 3));
        let sources = TargetSources::default();
        assert_eq!(sources.effective(), None);
        sources.set(Source::Dhcp, Some(c));
        assert_eq!(sources.effective_source(), Some((c, Source::Dhcp)));
        sources.set(Source::Cmdline, Some(a));
        sources.set(Source::File, Some(b));
        assert_eq!(sources.effective_source(), Some((a, Source::Cmdline)));
        sources.set(Source::Cmdline, None);
        assert_eq!(sources.effective_source(), Some((b, Source::File)));
        assert_eq!(sources.get(Source::Dhcp), Some(c));
        sources.set(Source::File, None);
        sources.set(Source::Dhcp, None);
        assert_eq!(sources.effective(), None);
        let names = [Source::Cmdline, Source::File, Source::Dhcp].map(Source::as_str);
        assert_eq!(names, ["cmdline", "file", "dhcp"]);
    }

    #[test]
    fn target_words_round_trip() {
        let target = t([255, 0, 1, 254], 65535);
        assert_eq!(unpack_target(pack_target(target)), Some(target));
        assert_eq!(unpack_target(0), None);
    }
}
