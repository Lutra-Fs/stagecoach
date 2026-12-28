//! Shared absolute-time arithmetic for adapters, agenda, and the calendar fake.
use chrono::{DateTime, FixedOffset, NaiveDate, TimeZone};
use chrono_tz::Tz;
use stagecoach_types::calendar::{BusyInterval, CalendarError, Component, Event, EventTime};

pub fn invalid(message: &str) -> CalendarError {
    CalendarError::Other(message.into())
}
pub fn timestamp(value: &str) -> Result<DateTime<FixedOffset>, CalendarError> {
    DateTime::parse_from_rfc3339(value)
        .map_err(|_| invalid("use RFC 3339 timestamps with explicit offsets"))
}
pub fn range(
    from: &str,
    to: &str,
) -> Result<(DateTime<FixedOffset>, DateTime<FixedOffset>), CalendarError> {
    let (from, to) = (timestamp(from)?, timestamp(to)?);
    if to <= from || to.signed_duration_since(from).num_seconds() > 366 * 86400 {
        return Err(invalid("use an increasing date range of at most 366 days"));
    }
    Ok((from, to))
}
pub fn timezone(value: &str) -> Result<Tz, CalendarError> {
    value
        .parse()
        .map_err(|_| invalid("configure a known IANA calendar timezone"))
}
pub fn date(value: &str) -> Result<NaiveDate, CalendarError> {
    if value.len() != 10 {
        return Err(invalid("use YYYY-MM-DD dates"));
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| invalid("use YYYY-MM-DD dates"))
}
pub fn midnight(day: NaiveDate, zone: Tz) -> Result<DateTime<FixedOffset>, CalendarError> {
    zone.from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap())
        .single()
        .map(|v| v.fixed_offset())
        .ok_or_else(|| {
            invalid("calendar boundary is ambiguous in its timezone; use an explicit range")
        })
}
pub fn event_bounds(
    event: &Event,
    zone: Option<&str>,
) -> Result<(DateTime<FixedOffset>, DateTime<FixedOffset>), CalendarError> {
    let (start, end) = match (&event.start, &event.end) {
        (Some(EventTime::DateTime(a)), Some(EventTime::DateTime(b))) => {
            (timestamp(a)?, timestamp(b)?)
        }
        (Some(EventTime::Date(a)), Some(EventTime::Date(b))) => {
            let tz = timezone(
                zone.ok_or_else(|| invalid("all-day event requires a calendar timezone"))?,
            )?;
            (midnight(date(a)?, tz)?, midnight(date(b)?, tz)?)
        }
        _ => {
            return Err(invalid(
                "event start and end must use the same time representation",
            ))
        }
    };
    if end < start {
        return Err(invalid("event ends before it starts"));
    }
    Ok((start, end))
}
/// Bounds validation that takes either component: an event needs consistent start/end,
/// a to-do needs none (an invalid DUE is still an error).
pub fn item_bounds(item: &Event, zone: Option<&str>) -> Result<(), CalendarError> {
    match item.component {
        Component::Event => {
            if item.start.is_none() || item.end.is_none() {
                return Err(invalid("an event needs a start and an end"));
            }
            event_bounds(item, zone)?;
        }
        Component::Todo => {
            if let Some(EventTime::Date(v)) = &item.due {
                date(v)?;
            }
        }
    }
    Ok(())
}
/// When a to-do is due: its DUE as an absolute instant (midnight in the calendar timezone for
/// a date-only DUE). `None` for an undated to-do and for any other component; never an event's
/// start.
pub fn due_at(
    item: &Event,
    zone: Option<&str>,
) -> Result<Option<DateTime<FixedOffset>>, CalendarError> {
    Ok(match (&item.component, &item.due) {
        (Component::Todo, Some(EventTime::DateTime(v))) => Some(timestamp(v)?),
        (Component::Todo, Some(EventTime::Date(v))) => {
            let tz = timezone(
                zone.ok_or_else(|| invalid("a dated to-do requires a calendar timezone"))?,
            )?;
            Some(midnight(date(v)?, tz)?)
        }
        _ => None,
    })
}
pub fn busy_events(
    events: &[Event],
    zone: Option<&str>,
    from: &str,
    to: &str,
) -> Result<Vec<BusyInterval>, CalendarError> {
    let mut intervals = Vec::new();
    for event in events {
        if event.recurrence.as_deref() == Some("recurring series")
            || (event.recurring && event.recurrence_id.is_none())
        {
            return Err(invalid(
                "recurring events need occurrence expansion before computing free time",
            ));
        }
        if event.busy && event.component == Component::Event {
            let (start, end) = event_bounds(event, zone)?;
            if start < end {
                intervals.push(BusyInterval {
                    start: start.to_rfc3339(),
                    end: end.to_rfc3339(),
                });
            }
        }
    }
    merge_busy(&intervals, from, to)
}
pub fn merge_busy(
    intervals: &[BusyInterval],
    from: &str,
    to: &str,
) -> Result<Vec<BusyInterval>, CalendarError> {
    let (from, to) = range(from, to)?;
    let mut spans = Vec::new();
    for interval in intervals {
        let (start, end) = (timestamp(&interval.start)?, timestamp(&interval.end)?);
        if end < start {
            return Err(invalid("backend returned an inverted busy interval"));
        }
        let (start, end) = (start.max(from), end.min(to));
        if start < end {
            spans.push((start, end));
        }
    }
    spans.sort_by_key(|s| s.0);
    let mut merged: Vec<(DateTime<FixedOffset>, DateTime<FixedOffset>)> = Vec::new();
    for (start, end) in spans {
        if let Some(last) = merged.last_mut().filter(|last| start <= last.1) {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    Ok(merged
        .into_iter()
        .map(|(start, end)| BusyInterval {
            start: start.to_rfc3339(),
            end: end.to_rfc3339(),
        })
        .collect())
}
/// The shortest gap worth showing as free time.
const FREE_GAP_SECONDS: i64 = 30 * 60;
pub fn free_gaps(
    intervals: &[BusyInterval],
    from: &str,
    to: &str,
) -> Result<Vec<BusyInterval>, CalendarError> {
    let (mut cursor, end) = range(from, to)?;
    let mut gaps = Vec::new();
    for interval in merge_busy(intervals, from, to)? {
        let start = timestamp(&interval.start)?;
        if start.signed_duration_since(cursor).num_seconds() >= FREE_GAP_SECONDS {
            gaps.push(BusyInterval {
                start: cursor.to_rfc3339(),
                end: start.to_rfc3339(),
            });
        }
        cursor = timestamp(&interval.end)?;
    }
    if end.signed_duration_since(cursor).num_seconds() >= FREE_GAP_SECONDS {
        gaps.push(BusyInterval {
            start: cursor.to_rfc3339(),
            end: end.to_rfc3339(),
        });
    }
    Ok(gaps)
}
