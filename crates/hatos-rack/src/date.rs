//! Calendar dates for the package dates that `rack info` prints.

/// The UTC calendar date (`YYYY-MM-DD`) of a Unix time in seconds.
#[must_use]
pub fn civil_date(unix: u64) -> String {
    // Days since 1970-01-01 shifted to the 400-year cycle that starts on 0000-03-01 (the
    // proleptic Gregorian calendar; the algorithm is Howard Hinnant's `civil_from_days`).
    let days = i64::try_from(unix / 86_400).unwrap_or(i64::MAX);
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::civil_date;

    #[test]
    fn formats_the_epoch_leap_days_and_the_end_of_the_catalog_range() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(951_782_400), "2000-02-29");
        assert_eq!(civil_date(1_767_225_599), "2025-12-31");
        assert_eq!(civil_date(1_767_225_600), "2026-01-01");
        assert_eq!(civil_date(253_402_300_799), "9999-12-31");
    }
}
