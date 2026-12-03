#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimeArg {
    Now,
    AbsoluteMs(u64),
    AgoMs(u64),
}
impl TimeArg {
    pub fn resolve(&self, now: u64) -> u64 {
        match *self {
            Self::Now => now,
            Self::AbsoluteMs(ms) => ms,
            Self::AgoMs(ms) => now.saturating_sub(ms),
        }
    }
}
pub fn parse_time_arg(value: &str) -> Result<TimeArg, String> {
    let invalid = || {
        format!(
            "invalid time '{value}': use Unix seconds, now, or a single relative duration such as 5m (compound durations are not supported)"
        )
    };
    if value == "now" {
        return Ok(TimeArg::Now);
    }
    let relative = value.strip_prefix('-').unwrap_or(value);
    if let Some(unit) = relative.chars().last().filter(char::is_ascii_alphabetic) {
        let multiplier: u64 = match unit {
            's' => 1_000,
            'm' => 60_000,
            'h' => 3_600_000,
            'd' => 86_400_000,
            _ => return Err(invalid()),
        };
        let number = &relative[..relative.len() - 1];
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        return number
            .parse::<u64>()
            .ok()
            .and_then(|n| n.checked_mul(multiplier))
            .map(TimeArg::AgoMs)
            .ok_or_else(invalid);
    }
    let (seconds, fraction) = value
        .split_once('.')
        .map_or((value, None), |(s, f)| (s, Some(f)));
    if seconds.is_empty() || !seconds.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let ms = match fraction {
        None => 0,
        Some(f) if (1..=3).contains(&f.len()) && f.bytes().all(|b| b.is_ascii_digit()) => {
            f.parse::<u64>().map_err(|_| invalid())?
                * 10_u64.pow(3 - u32::try_from(f.len()).map_err(|_| invalid())?)
        }
        Some(_) => return Err(invalid()),
    };
    seconds
        .parse::<u64>()
        .ok()
        .and_then(|s| s.checked_mul(1000))
        .and_then(|s| s.checked_add(ms))
        .map(TimeArg::AbsoluteMs)
        .ok_or_else(invalid)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn times() {
        for (s, expected) in [
            ("now", TimeArg::Now),
            ("0", TimeArg::AbsoluteMs(0)),
            ("1733212345", TimeArg::AbsoluteMs(1_733_212_345_000)),
            ("1.2", TimeArg::AbsoluteMs(1200)),
            ("1.250", TimeArg::AbsoluteMs(1250)),
            ("5m", TimeArg::AgoMs(300_000)),
            ("-5m", TimeArg::AgoMs(300_000)),
            ("2h", TimeArg::AgoMs(7_200_000)),
            ("1d", TimeArg::AgoMs(86_400_000)),
        ] {
            assert_eq!(parse_time_arg(s).unwrap(), expected);
        }
        assert_eq!(parse_time_arg("1d").unwrap().resolve(1000), 0);
        assert_eq!(parse_time_arg("now").unwrap().resolve(900_000), 900_000);
        assert_eq!(parse_time_arg("-5m").unwrap().resolve(900_000), 600_000);
        assert!(
            parse_time_arg("1h30m")
                .unwrap_err()
                .contains("compound durations are not supported")
        );
        for s in ["", "m", "5x", "1h30m", "1.2500", "18446744073709551615d"] {
            assert!(parse_time_arg(s).is_err(), "{s}");
        }
    }
}
