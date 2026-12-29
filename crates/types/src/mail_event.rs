use crate::{
    calendar::EventTime, Envelope, EventChangeKind, MailEventCandidate, MailKey, Verdict,
    VerdictBody,
};
use chrono::{DateTime, NaiveDate};
use serde::{Deserialize, Serialize};

/// The `settings` key holding every event review that waits for the person, as one JSON array.
/// Stored beside the other operational settings so the database format stays at version 2.
pub const EVENT_REVIEWS: &str = "event_reviews";

/// Why an event candidate waits and what it proposes, recorded when its verdict is published
/// and removed once resolved: the event was created from the mail, the mail was filed, or it
/// left Inbox. Until then the mail is never filed automatically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventReview {
    pub key: MailKey,
    /// 1-based position of the candidate in the mail's verdict, as the plan names it.
    pub event_index: usize,
    pub title: String,
    /// `unconfirmed`, `attendees`, `reschedule`, `cancellation` or `invalid_time`: a code an
    /// interface names in its own words, never shown as-is.
    pub reason: String,
    pub change_kind: EventChangeKind,
    /// As the classifier printed them: `YYYY-MM-DD` or RFC 3339.
    pub start: String,
    pub end: Option<String>,
    pub has_attendees: bool,
    pub confirmed: bool,
    /// The mail's subject and sender, so a review can be shown without reading the mail.
    pub subject: String,
    pub sender: String,
    /// Where the mail was when the review was recorded (Inbox).
    pub folder: String,
    /// Epoch seconds.
    pub recorded_at: i64,
}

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
    let (start, end) = (timestamp(start)?, timestamp(end?)?);
    // The written iCalendar range must remain positive after truncation.
    (end.timestamp() > start.timestamp()).then(|| {
        (
            EventTime::DateTime(start.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
            EventTime::DateTime(end.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        )
    })
}

impl MailEventCandidate {
    pub fn times(&self) -> Option<(EventTime, EventTime)> {
        event_times(&self.start, self.end.as_deref())
    }

    /// Why sync writes this candidate only after the person reviews it: never for a confirmed,
    /// private creation.
    pub fn review_reason(&self) -> Option<&'static str> {
        if !self.confirmed {
            Some("unconfirmed")
        } else if self.has_attendees {
            Some("attendees")
        } else {
            match self.change_kind {
                EventChangeKind::Reschedule => Some("reschedule"),
                EventChangeKind::Cancel => Some("cancellation"),
                EventChangeKind::Create => None,
            }
        }
    }

    /// `review_reason`, or `invalid_time` when the time range is missing or unusable.
    pub fn needs_review(&self) -> Option<&'static str> {
        self.review_reason()
            .or_else(|| self.times().is_none().then_some("invalid_time"))
    }
}

impl EventReview {
    /// The reviews a verdict's event candidates need, in verdict order. Empty when every
    /// candidate may be written without asking.
    pub fn of(verdict: &Verdict, envelope: &Envelope, at: i64) -> Vec<Self> {
        let VerdictBody::Judged { events, .. } = &verdict.body else {
            return Vec::new();
        };
        events
            .iter()
            .enumerate()
            .filter_map(|(index, candidate)| {
                Some(Self {
                    key: verdict.key.clone(),
                    event_index: index + 1,
                    title: candidate.title.clone(),
                    reason: candidate.needs_review()?.into(),
                    change_kind: candidate.change_kind,
                    start: candidate.start.clone(),
                    end: candidate.end.clone(),
                    has_attendees: candidate.has_attendees,
                    confirmed: candidate.confirmed,
                    subject: envelope.subject.clone(),
                    sender: envelope.from_addr.clone(),
                    folder: envelope.at.folder.clone(),
                    recorded_at: at,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn event_ranges_are_checked_at_whole_second_precision() {
        let start = "2026-11-15T09:00:00.123Z";
        assert!(event_times(start, Some("2026-11-15T09:00:00.999Z")).is_none());
        assert_eq!(
            event_times(start, Some("2026-11-15T09:00:01.100Z"))
                .unwrap()
                .0,
            EventTime::DateTime("2026-11-15T09:00:00Z".into())
        );
    }
}
