//! Panic-report destination: where the kernel sends its panic record.
//!
//! A [`PanicTarget`] is an IPv4 address and UDP port. It can come from three
//! sources, tried in this order by [`resolve`]: the kernel command line
//! ([`from_cmdline`]), a config file on the persistent disk ([`from_file`]),
//! and a DHCP option ([`from_dhcp_option`], option [`DHCP_OPTION`]).
//! Parsing never allocates. `0.0.0.0`, `255.255.255.255` and port 0 are
//! rejected because they are not valid destinations.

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
/// key takes its last value. Both keys are required.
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
            "ip" => ip = parse_ip(value),
            "port" => port = parse_port(value),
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

/// Pick the first present target: command line, then file, then DHCP.
#[must_use]
pub fn resolve(
    cmdline: Option<PanicTarget>,
    file: Option<PanicTarget>,
    dhcp: Option<PanicTarget>,
) -> Option<PanicTarget> {
    cmdline.or(file).or(dhcp)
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
    }

    #[test]
    fn resolve_none_when_all_absent() {
        assert_eq!(resolve(None, None, None), None);
    }
}
