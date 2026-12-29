//! The one rule for a deadline in a model answer: a date, or an RFC 3339 date-time with an explicit offset.

/// The stored spelling of `YYYY-MM-DD`, or of RFC 3339 with `Z` or `±HH:MM` (which allows lower-case `t` and `z`).
/// `None` for anything else: floating, partial and impossible values are invalid answers.
pub(crate) fn normalized(value: &str) -> Option<String> {
    let date = chrono::NaiveDate::parse_from_str(value.get(..10)?, "%Y-%m-%d").ok()?;
    if value.len() == 10 {
        return (date.format("%Y-%m-%d").to_string() == value).then(|| value.into());
    }
    let value = value.to_ascii_uppercase();
    (value.as_bytes()[10] == b'T' && chrono::DateTime::parse_from_rfc3339(&value).is_ok()).then(
        || {
            if let Some((head, fraction)) = value.split_once('.') {
                format!(
                    "{head}{}",
                    fraction.trim_start_matches(|c: char| c.is_ascii_digit())
                )
            } else {
                value
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::normalized;
    #[test]
    fn accepts_dates_and_offset_date_times_only() {
        for good in [
            "2026-11-30",
            "2024-02-29",
            "2000-02-29",
            "2026-11-30T23:59:59Z",
            "2026-11-30T09:00:00+11:00",
            "2026-11-30T09:00:00-05:30",
            "2026-11-30T00:00:00+23:59",
        ] {
            assert_eq!(normalized(good).as_deref(), Some(good));
        }
        assert_eq!(
            normalized("2026-11-30t09:00:00z").as_deref(),
            Some("2026-11-30T09:00:00Z")
        );
        assert_eq!(
            normalized("2026-11-30T09:00:00.123Z").unwrap(),
            "2026-11-30T09:00:00Z"
        );
        assert_eq!(
            normalized("2026-11-30T09:00:00.5+10:00").unwrap(),
            "2026-11-30T09:00:00+10:00"
        );
        for bad in [
            "2026-11-30T09:00",       // no seconds: floating, not RFC 3339
            "2026-11-30 09:00:00Z",   // space separator
            "2026-11-30T09:00:00",    // no offset: floating
            "2026-11-30T09:00:00+11", // partial offset
            "2026-11-30T24:00:00Z",
            "2026-11-30T09:60:00Z",
            "2026-13-01",
            "2026-02-30",
            "2023-02-29",
            "26-11-30",
            "2026-11-3",
            "20261130",
            "2026-11-30.",
            "2026-11-30T09:00:00.",
            "2026-11-30T09:00:00+24:00",
            "2026-11-30T09:00:00+11:60",
            "",
            "soon",
            "２０２６-11-30",
            "2026-11-30T09:00:00+11:00 extra",
        ] {
            assert_eq!(normalized(bad), None, "{bad}");
        }
    }
}
