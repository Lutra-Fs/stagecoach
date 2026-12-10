use crate::{calendar::EventTime, MailEventCandidate};
use chrono::{DateTime, NaiveDate};

/// RFC 5545 end dates are exclusive. A date alone denotes one day.
/// A timed booking without an explicit end stays available for review.
pub fn event_times(start: &str, end: Option<&str>) -> Option<(EventTime, EventTime)> {
    let date = |s: &str| {
        let value = NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?;
        (s.len() == 10 && value.to_string() == s).then_some(value)
    };
    if let Some(day) = date(start) {
        let end = match end {
            Some(s) => date(s)?,
            None => day.succ_opt()?,
        };
        return (end > day).then(|| {
            (
                EventTime::Date(start.into()),
                EventTime::Date(end.to_string()),
            )
        });
    }
    let timestamp = |s: &str| {
        s.as_bytes()
            .get(10)
            .filter(|c| c.eq_ignore_ascii_case(&b'T'))?;
        DateTime::parse_from_rfc3339(s).ok()
    };
    let end = end?;
    (timestamp(end)? > timestamp(start)?).then(|| {
        (
            EventTime::DateTime(start.to_ascii_uppercase()),
            EventTime::DateTime(end.to_ascii_uppercase()),
        )
    })
}

impl MailEventCandidate {
    pub fn times(&self) -> Option<(EventTime, EventTime)> {
        event_times(&self.start, self.end.as_deref())
    }
}
