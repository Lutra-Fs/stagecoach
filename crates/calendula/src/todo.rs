//! VTODO parsing from raw iCalendar sources, read through the component-agnostic item API.
pub mod lists;
use crate::{nonempty, time};
use stagecoach_types::calendar::{
    Attendee, CalendarError, CalendarPerson, Component, Event, EventTime,
};
use std::io::Cursor;

/// New mail-linked VTODO, before the conditional create assigns its resource id.
pub fn mail_todo(
    uid: String,
    calendar: String,
    title: String,
    description: String,
    due: Option<EventTime>,
) -> Event {
    Event {
        id: String::new(),
        uid,
        recurrence_id: None,
        recurring: false,
        component: Component::Todo,
        timezone: None,
        organizer: None,
        sequence: 0,
        status: None,
        transparency: None,
        calendar,
        title,
        start: None,
        end: None,
        due,
        completed: None,
        priority: None,
        location: None,
        description: Some(description),
        attendees: vec![],
        recurrence: None,
        revision: None,
        source: None,
        busy: false,
    }
}

/// An iCalendar DATE-TIME value (RFC 5545 3.3.5) as an RFC 3339 string with an explicit
/// offset — the form the typed contract carries everywhere. A TZID parameter resolves a
/// floating value in that zone; a floating value without one is local time in the
/// calendar's configured zone (RFC 5545 3.3.5: a floating date-time is local to the
/// observer — this observer is the calendar the item lives in). Ambiguous or nonexistent
/// local times refuse that one item. Bytes are validated before any slicing, so
/// malformed text from a server is an error, never a panic (reads run under the calendar
/// mutex).
pub(crate) fn stamp_text(
    raw: &str,
    tzid: Option<&str>,
    calendar_zone: Option<&str>,
) -> Result<String, CalendarError> {
    let bad = || time::invalid("invalid iCalendar DATE-TIME value");
    let digits = |span: &[u8]| span.iter().all(|b| b.is_ascii_digit());
    let bytes = raw.as_bytes();
    // 15 characters of date and time, then nothing (floating), `Z` (16), or an offset (20).
    if !matches!(bytes.len(), 15 | 16 | 20)
        || bytes[8] != b'T'
        || !digits(&bytes[..8])
        || !digits(&bytes[9..15])
    {
        return Err(bad());
    }
    let date = std::str::from_utf8(&bytes[..8]).map_err(|_| bad())?;
    let clock = std::str::from_utf8(&bytes[9..15]).map_err(|_| bad())?;
    let composed = format!(
        "{}-{}-{}T{}:{}:{}",
        &date[..4],
        &date[4..6],
        &date[6..8],
        &clock[..2],
        &clock[2..4],
        &clock[4..6]
    );
    let zone = &bytes[15..];
    let text = if zone == b"Z" || zone == b"+0000" || zone == b"-0000" {
        // An explicit offset beside a TZID is contradictory; the value's own marker wins.
        format!("{composed}+00:00")
    } else if zone.len() == 5 && (zone[0] == b'+' || zone[0] == b'-') && digits(&zone[1..]) {
        let zone = std::str::from_utf8(zone).map_err(|_| bad())?;
        format!("{composed}{}:{}", &zone[..3], &zone[3..])
    } else if zone.is_empty() {
        let named = tzid.or(calendar_zone).ok_or_else(|| {
            time::invalid(
                "floating date-time with no calendar timezone to read it in; configure [calendar] timezone",
            )
        })?;
        let zone = time::timezone(named.trim_matches('"'))
            .map_err(|_| time::invalid("the date-time names a timezone that cannot be resolved"))?;
        use chrono::TimeZone as _;
        let naive = naive_from(date, clock).ok_or_else(bad)?;
        return zone
            .from_local_datetime(&naive)
            .single()
            .ok_or_else(|| time::invalid("date-time is ambiguous or nonexistent in its timezone"))
            .map(|at| at.fixed_offset().to_rfc3339());
    } else {
        return Err(bad());
    };
    // The calendar values themselves (Feb 30 and friends) are validated here.
    time::timestamp(&text).map(|at| at.to_rfc3339())
}

/// Parse a VTODO object for reading: the master when the object holds one, or a master
/// with its RECURRENCE-ID overrides (a recurring to-do stays readable; `recurring`/
/// `recurrence` mark it read-only, and writes are gated elsewhere). Anything else that
/// holds more than one VTODO — unrelated items the write gate would refuse — is a read
/// error too, so a malformed object never silently shrinks to its first component.
pub fn todo(
    raw: &str,
    calendar: &str,
    id: &str,
    zone: Option<&str>,
) -> Result<Event, CalendarError> {
    nonempty(calendar)?;
    nonempty(id)?;
    let object = object(raw)?;
    if object.events != 0 || object.journals != 0 {
        return Err(time::invalid(
            "object mixes components; only VEVENT and VTODO are understood",
        ));
    }
    if object.todos.is_empty() {
        return Err(time::invalid("object holds no VTODO"));
    }
    // One shape holds several VTODOs, a series: exactly one master (no RECURRENCE-ID) and
    // overrides that name its UID, in any order. Anything else is a read error.
    let master = master(&object.todos)?;
    // The master carries the UID and SUMMARY a list shows; overrides refine occurrences.
    let mut event = todo_item(&object.todos[master], calendar, zone)?;
    event.id = id.into();
    event.source = Some(raw.to_owned());
    event.revision = object.revision.clone();
    Ok(event)
}

/// The remaining components of a series object — its RECURRENCE-ID overrides — for the
/// shared `CalendarObject` contract. Empty for a plain single-component object; the
/// master itself is what [`todo`] returns.
pub fn overrides(
    raw: &str,
    calendar: &str,
    zone: Option<&str>,
) -> Result<Vec<Event>, CalendarError> {
    let object = object(raw)?;
    let master = master(&object.todos)?;
    let mut rest = Vec::new();
    for (at, component) in object.todos.into_iter().enumerate() {
        if at == master {
            continue;
        }
        let mut event = todo_item(&component, calendar, zone)?;
        // Overrides refine occurrences; they are not independently addressable items.
        event.source = None;
        rest.push(event);
    }
    Ok(rest)
}

/// The index of a series' master: the one VTODO without RECURRENCE-ID, every other one an
/// override with the master's UID. A single component is its own master.
fn master(todos: &[ical::parser::ical::component::IcalTodo]) -> Result<usize, CalendarError> {
    use ical::parser::Component as _;
    let value = |c: &ical::parser::ical::component::IcalTodo, name: &str| {
        c.get_property(name).and_then(|p| p.value.clone())
    };
    if todos.len() == 1 {
        return Ok(0);
    }
    let masters: Vec<usize> = (0..todos.len())
        .filter(|&at| value(&todos[at], "RECURRENCE-ID").is_none())
        .collect();
    let refused = || {
        time::invalid("object holds more than one VTODO that is not a master with its overrides")
    };
    let [master] = masters[..] else {
        return Err(refused());
    };
    let uid = value(&todos[master], "UID").ok_or_else(refused)?;
    if todos
        .iter()
        .all(|c| value(c, "UID").as_deref() == Some(uid.as_str()))
    {
        Ok(master)
    } else {
        Err(refused())
    }
}

struct Parsed {
    todos: Vec<ical::parser::ical::component::IcalTodo>,
    events: usize,
    journals: usize,
    revision: Option<String>,
}

pub(super) fn known_non_todo(raw: &str) -> bool {
    use ical::parser::Component as _;
    calendar_object(raw).is_ok_and(|c| {
        c.todos.is_empty()
            && !(c.events.is_empty() && c.journals.is_empty())
            && c.events
                .iter()
                .map(|e| e.get_property("UID"))
                .chain(c.journals.iter().map(|j| j.get_property("UID")))
                .all(|p| {
                    p.and_then(|p| p.value.as_deref())
                        .is_some_and(|uid| !uid.trim().is_empty())
                })
    })
}

fn calendar_object(
    raw: &str,
) -> Result<ical::parser::ical::component::IcalCalendar, CalendarError> {
    let mut parser = ical::IcalParser::new(Cursor::new(raw.as_bytes()));
    let calendar = parser
        .next()
        .ok_or_else(|| time::invalid("missing calendar source"))?
        .map_err(|_| time::invalid("invalid calendar source"))?;
    if parser.next().is_some() {
        return Err(time::invalid("one calendar object at a time"));
    }
    Ok(calendar)
}

fn object(raw: &str) -> Result<Parsed, CalendarError> {
    let calendar = calendar_object(raw)?;
    Ok(Parsed {
        todos: calendar.todos,
        events: calendar.events.len(),
        journals: calendar.journals.len(),
        revision: calendar
            .properties
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case("ETAG") || p.name.eq_ignore_ascii_case("X-ETAG"))
            .and_then(|p| p.value.clone()),
    })
}

/// Build the typed item from one parsed VTODO. The server object id and ETag are attached
/// by the caller; `item read` reports both beside the contents.
pub fn todo_item(
    component: &ical::parser::ical::component::IcalTodo,
    calendar: &str,
    zone: Option<&str>,
) -> Result<Event, CalendarError> {
    use ical::parser::Component as _;
    let property = |name: &str| component.get_property(name);
    let value = |name: &str| -> Result<Option<String>, CalendarError> {
        Ok(property(name)
            .and_then(|p| p.value.clone())
            .map(|v| unescape(&v)))
    };
    nonempty(&value("UID")?.ok_or_else(|| time::invalid("VTODO requires a UID"))?)?;
    // A VTODO may carry a DTSTART (some servers put one there). A to-do occupies no
    // time, so it is validated only far enough to know the item is readable — resolved
    // in its own zone exactly like a DUE — and then dropped from the typed item.
    if let Some(p) = property("DTSTART") {
        let raw = p.value.as_deref().unwrap_or_default();
        let tzid = p
            .params
            .as_ref()
            .into_iter()
            .flatten()
            .find(|(k, _)| k.eq_ignore_ascii_case("TZID"))
            .and_then(|(_, v)| v.first())
            .cloned();
        // A date (DTSTART;VALUE=DATE:20261120, as Apple Reminders writes it) is eight
        // digits; anything else is a date-time read like a DUE.
        let date = raw.len() == 8 && raw.bytes().all(|b| b.is_ascii_digit());
        if !date && stamp_text(raw, tzid.as_deref(), zone).is_err() {
            return Err(time::invalid("DTSTART on a to-do cannot be read"));
        }
    }
    let due = match property("DUE") {
        None => None,
        Some(p) => {
            let raw = p
                .value
                .as_deref()
                .ok_or_else(|| time::invalid("DUE requires a value"))?;
            Some(due_of(raw, p.params.as_deref().unwrap_or(&[]), zone)?)
        }
    };
    let completed = match property("COMPLETED") {
        None => None,
        Some(p) => {
            let raw = p
                .value
                .as_deref()
                .ok_or_else(|| time::invalid("COMPLETED requires a value"))?;
            // RFC 5545: COMPLETED is UTC, so no zone is consulted.
            let text = stamp_text(raw, None, None)?;
            let stamp = time::timestamp(&text)?;
            if stamp != stamp.with_timezone(&chrono::Utc) || stamp.timestamp_subsec_nanos() != 0 {
                return Err(time::invalid("COMPLETED requires a UTC date-time"));
            }
            Some(text)
        }
    };
    let priority = match property("PRIORITY") {
        None => None,
        Some(p) => {
            let raw = p
                .value
                .as_deref()
                .ok_or_else(|| time::invalid("PRIORITY requires a value"))?;
            Some(
                raw.parse::<u32>()
                    .map_err(|_| time::invalid("PRIORITY must be 0..=9"))?
                    .min(9),
            )
        }
    };
    let attendees = component
        .properties
        .iter()
        .filter(|p| p.name.eq_ignore_ascii_case("ATTENDEE"))
        .map(|p| {
            let address = p
                .value
                .clone()
                .ok_or_else(|| time::invalid("missing attendee address"))?;
            // The same normalization the event projection applies: a bare address gains
            // its scheme, so identity comparisons never see two spellings of one person.
            let address = if address.contains(':') {
                address
            } else {
                format!("mailto:{address}")
            };
            let status = p
                .params
                .as_ref()
                .into_iter()
                .flatten()
                .find(|(name, _)| name.eq_ignore_ascii_case("PARTSTAT"))
                .and_then(|(_, values)| values.first())
                .cloned();
            Ok(Attendee { address, status })
        })
        .collect::<Result<_, CalendarError>>()?;
    let organizer = property("ORGANIZER").map(|p| {
        let address = p.value.clone().unwrap_or_default();
        CalendarPerson {
            address: if address.contains(':') {
                address
            } else {
                format!("mailto:{address}")
            },
            name: p
                .params
                .as_ref()
                .into_iter()
                .flatten()
                .find(|(name, _)| name.eq_ignore_ascii_case("CN"))
                .and_then(|(_, values)| values.first())
                .cloned(),
        }
    });
    let recurring = component.properties.iter().any(|p| {
        matches!(
            p.name.to_ascii_uppercase().as_str(),
            "RRULE" | "RDATE" | "EXDATE" | "EXRULE" | "RECURRENCE-ID"
        )
    });
    let recurrence_id = property("RECURRENCE-ID")
        .and_then(|p| p.value.clone())
        .map(|v| unescape(&v));
    let recurrence = recurring.then(|| {
        recurrence_id
            .as_deref()
            .map(|id| format!("RECURRENCE-ID:{id}"))
            .unwrap_or_else(|| "recurring series".into())
    });
    let mut event = Event {
        id: String::new(),
        uid: value("UID")?.unwrap_or_default(),
        recurrence_id,
        recurring,
        component: Component::Todo,
        // A VTODO has no TRANSP and occupies no time.
        timezone: None,
        organizer,
        sequence: property("SEQUENCE")
            .and_then(|p| p.value.as_deref())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0),
        status: property("STATUS").and_then(|p| p.value.clone()),
        transparency: None,
        calendar: calendar.into(),
        title: value("SUMMARY")?.unwrap_or_default(),
        start: None,
        end: None,
        due,
        completed,
        priority,
        location: value("LOCATION")?,
        description: value("DESCRIPTION")?,
        attendees,
        recurrence,
        revision: None,
        source: None,
        busy: false,
    };
    // The zone this item's floating times are read in, so a renderer comparing an
    // unchanged DUE resolves the original exactly as the reader did.
    event.timezone = zone.map(str::to_owned);
    // The same canonical spelling writes apply, so a submitted `Z` and a read-back
    // `+00:00` compare equal (finding 1).
    crate::source::normalize(&mut event);
    crate::source::precision(&event)?;
    Ok(event)
}

/// Interpret one DUE property — its value and its parameters together — as the typed
/// time. This is the one reading of a DUE line: the item reader above and the
/// unchanged-DUE check in `source::render_with` both go through it, so whatever order
/// the parameters stand in, whether VALUE is explicit and whatever extension parameters
/// a server adds, both sides resolve the line identically.
pub(crate) fn due_of(
    value: &str,
    params: &[(String, Vec<String>)],
    calendar_zone: Option<&str>,
) -> Result<EventTime, CalendarError> {
    let param = |name: &str| {
        params
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .and_then(|(_, values)| values.first())
    };
    let explicit = param("VALUE").map(|v| v.to_ascii_uppercase());
    let date_only = match explicit.as_deref() {
        // An explicit kind wins over the value's shape: VALUE=DATE-TIME is a date-time
        // even at eight digits, and only VALUE=DATE names a date.
        Some("DATE") => true,
        Some(_) => false,
        None => value.len() == 8,
    };
    if date_only {
        let text = date_text(value)?;
        time::date(&text)?;
        Ok(EventTime::Date(text))
    } else {
        let mut text = stamp_text(value, param("TZID").map(String::as_str), calendar_zone)?;
        // The same canonical spelling every typed item carries, so the reader and the
        // unchanged-DUE check compare identical strings for the same line.
        crate::source::canonical(&mut text);
        Ok(EventTime::DateTime(text))
    }
}

/// The typed DUE of the first DUE property of a raw object, unfolded and parsed exactly
/// as the item reader parses it. `Ok(None)` when the object carries no DUE; `Err` when
/// it carries one that cannot be read (the caller decides what that means).
pub(crate) fn due_in(
    raw: &str,
    calendar_zone: Option<&str>,
) -> Result<Option<EventTime>, CalendarError> {
    let logical = crate::unfold(raw);
    let Some(line) = logical.lines().find(|line| {
        line.split([':', ';'])
            .next()
            .is_some_and(|key| key.eq_ignore_ascii_case("DUE"))
    }) else {
        return Ok(None);
    };
    let property = one_property(line)?;
    let value = property
        .value
        .as_deref()
        .ok_or_else(|| time::invalid("DUE requires a value"))?;
    due_of(
        value,
        property.params.as_deref().unwrap_or(&[]),
        calendar_zone,
    )
    .map(Some)
}

/// One logical content line as a property, read by the same parser the item reader uses,
/// so parameter quoting, order and extension parameters are interpreted identically.
fn one_property(line: &str) -> Result<ical::property::Property, CalendarError> {
    ical::property::PropertyParser::from_reader(std::io::Cursor::new(line.as_bytes()))
        .next()
        .ok_or_else(|| time::invalid("malformed content line"))?
        .map_err(|_| time::invalid("malformed content line"))
}

pub(crate) fn date_text(raw: &str) -> Result<String, CalendarError> {
    if raw.len() != 8 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(time::invalid("use YYYYMMDD date values"));
    }
    Ok(format!("{}-{}-{}", &raw[..4], &raw[4..6], &raw[6..8]))
}

/// An iCalendar `YYYYMMDD` + `HHMMSS` pair as a naive date-time for zone resolution.
fn naive_from(date: &str, clock: &str) -> Option<chrono::NaiveDateTime> {
    let date = chrono::NaiveDate::parse_from_str(date, "%Y%m%d").ok()?;
    let (h, m, s) = (
        clock.get(..2)?.parse().ok()?,
        clock.get(2..4)?.parse().ok()?,
        clock.get(4..6)?.parse().ok()?,
    );
    date.and_hms_opt(h, m, s)
}

fn unescape(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(if next == 'n' || next == 'N' {
                    '\n'
                } else {
                    next
                });
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use stagecoach_types::calendar::Component;

    const RAW: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VTODO\r\nUID:todo-1\r\nSUMMARY:Call the bank\r\nDUE;VALUE=DATE:20261120\r\nSTATUS:NEEDS-ACTION\r\nPRIORITY:5\r\nDESCRIPTION:About the fee\r\nX-PRIVATE:keep\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";

    #[test]
    fn parses_due_status_priority_and_preserves_the_source() {
        let event = todo(RAW, "personal", "object-1.ics", None).unwrap();
        assert_eq!(event.component, Component::Todo);
        assert_eq!(event.uid, "todo-1");
        assert_eq!(event.title, "Call the bank");
        assert_eq!(event.due, Some(EventTime::Date("2026-11-20".into())));
        assert_eq!(event.status.as_deref(), Some("NEEDS-ACTION"));
        assert_eq!(event.priority, Some(5));
        assert_eq!(event.description.as_deref(), Some("About the fee"));
        assert!(!event.busy);
        assert_eq!(event.source.as_deref(), Some(RAW));
        assert_eq!(event.id, "object-1.ics");
    }

    #[test]
    fn datetime_due_and_completed_parse_with_offsets_and_utc() {
        let raw = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:t2\r\nDUE:20261120T090000Z\r\nCOMPLETED:20261119T220000Z\r\nSTATUS:COMPLETED\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let event = todo(raw, "c", "i", None).unwrap();
        assert_eq!(
            event.due,
            Some(EventTime::DateTime("2026-11-20T09:00:00Z".into()))
        );
        assert_eq!(event.completed.as_deref(), Some("2026-11-19T22:00:00Z"));
        assert_eq!(event.status.as_deref(), Some("COMPLETED"));
    }

    #[test]
    fn recurring_todos_are_marked_read_only() {
        let raw = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:t3\r\nRRULE:FREQ=DAILY\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let event = todo(raw, "c", "i", None).unwrap();
        assert!(event.recurring);
        assert!(event.recurrence.is_some());
    }

    #[test]
    fn mixed_or_empty_objects_are_refused_and_series_are_readable() {
        // Mixing kinds, or no component at all, is a read error.
        for raw in [
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:e\r\nEND:VEVENT\r\nBEGIN:VTODO\r\nUID:t\r\nEND:VTODO\r\nEND:VCALENDAR\r\n",
            "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n",
        ] {
            assert!(todo(raw, "c", "i", None).is_err(), "{raw:?}");
        }
        // A master plus its RECURRENCE-ID override is one readable, read-only series
        // (review round 2, finding 5): the write gate lives in the mutation path.
        let series = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:series\r\nSUMMARY:Water the plants\r\nRRULE:FREQ=DAILY\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:series\r\nSUMMARY:Water the plants (late)\r\nRECURRENCE-ID:20261121T090000Z\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let event = todo(series, "c", "i", None).unwrap();
        assert_eq!(event.uid, "series");
        assert_eq!(event.title, "Water the plants");
        assert!(event.recurring);
        assert!(event.recurrence.is_some());
        // Unrelated VTODOs in one object are still refused: they are not a series.
        let unrelated = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:a\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:b\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        assert!(todo(unrelated, "c", "i", None).is_err());
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;

    fn raw(due_line: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:t\r\nSUMMARY:S\r\n{due_line}\r\nSTATUS:NEEDS-ACTION\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
        )
    }

    #[test]
    fn a_tzid_due_is_resolved_in_its_own_zone_not_utc() {
        // Finding 2: 09:00 Sydney is 22:00 UTC the previous day, not 09:00 UTC.
        let event = todo(
            &raw("DUE;TZID=Australia/Sydney:20261120T090000"),
            "c",
            "i",
            None,
        )
        .unwrap();
        assert_eq!(
            event.due,
            Some(EventTime::DateTime("2026-11-19T22:00:00Z".into())),
            "{:?}",
            event.due
        );
    }

    #[test]
    fn floating_dues_resolve_in_the_calendar_zone_and_bad_zones_refuse() {
        // A floating DUE is local time in the
        // calendar's configured zone — 09:00 Sydney is 22:00 UTC the previous day.
        let event = todo(
            &raw("DUE:20261120T090000"),
            "c",
            "i",
            Some("Australia/Sydney"),
        )
        .unwrap();
        assert_eq!(
            event.due,
            Some(EventTime::DateTime("2026-11-19T22:00:00Z".into()))
        );
        // A TZID wins over the calendar zone when both could apply.
        let event = todo(
            &raw("DUE;TZID=Pacific/Auckland:20261120T090000"),
            "c",
            "i",
            Some("Australia/Sydney"),
        )
        .unwrap();
        assert_eq!(
            event.due,
            Some(EventTime::DateTime("2026-11-19T20:00:00Z".into()))
        );
        // An unknown zone cannot be resolved: that one item refuses.
        assert!(todo(
            &raw("DUE;TZID=Mars/Olympus:20261120T090000"),
            "c",
            "i",
            Some("Australia/Sydney")
        )
        .is_err());
        // No zone anywhere to read a floating value in: refuse rather than guess.
        assert!(todo(&raw("DUE:20261120T090000"), "c", "i", None).is_err());
        // An offset beside a TZID is contradictory; the value's own marker wins.
        let event = todo(
            &raw("DUE;TZID=Australia/Sydney:20261120T090000Z"),
            "c",
            "i",
            Some("Australia/Sydney"),
        )
        .unwrap();
        assert_eq!(
            event.due,
            Some(EventTime::DateTime("2026-11-20T09:00:00Z".into()))
        );
        // A floating DTSTART on a to-do reads (and is dropped): the item stays usable.
        assert!(todo(
            &raw("DTSTART:20261120T090000\r\nDUE;VALUE=DATE:20261120"),
            "c",
            "i",
            Some("Australia/Sydney")
        )
        .is_ok());
        assert!(todo(
            &raw("DTSTART:20261120T090000"),
            "c",
            "i",
            Some("Australia/Sydney")
        )
        .is_ok());
    }

    #[test]
    fn malformed_date_text_is_an_error_never_a_panic() {
        // Finding 4: multi-byte characters and short values must not slice a boundary.
        // Reads run under the calendar mutex, so a panic would poison it.
        for line in [
            "DUE:1234567éT090000Z",
            "DUE:1234567",
            "DUE:2026112éT090000Z",
            "DUE:20261120T09000Z",
            "DUE:20261120T09é000Z",
            "COMPLETED:1234567éT090000Z",
            "DUE:20261320T090000Z",
        ] {
            let result = std::panic::catch_unwind(|| todo(&raw(line), "c", "i", None));
            assert!(
                matches!(result, Ok(Err(_))),
                "{line:?} must be a refusal, not a panic"
            );
            assert!(todo(&raw(line), "c", "i", None).is_err(), "{line:?}");
        }
    }
}

#[cfg(test)]
mod production_tests {
    use super::*;

    fn raw(body: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:prod-1\r\nSUMMARY:Pay the water bill\r\n{body}\r\nSTATUS:NEEDS-ACTION\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
        )
    }

    #[test]
    fn every_real_due_shape_reads_in_the_calendar_zone() {
        // 1. Floating DUE: local time in the configured zone (09:00 Sydney = 22:00 UTC).
        let event = todo(
            &raw("DUE:20261120T090000"),
            "personal",
            "prod-1.ics",
            Some("Australia/Sydney"),
        )
        .unwrap();
        assert_eq!(
            event.due,
            Some(EventTime::DateTime("2026-11-19T22:00:00Z".into()))
        );
        // 2. A floating DTSTART beside it: readable, and the to-do still occupies no time.
        let event = todo(
            &raw("DTSTART:20261120T090000\r\nDUE:20261121T170000"),
            "personal",
            "prod-1.ics",
            Some("Australia/Sydney"),
        )
        .unwrap();
        assert_eq!(event.start, None, "a to-do carries no start");
        assert_eq!(
            event.due,
            Some(EventTime::DateTime("2026-11-21T06:00:00Z".into()))
        );
        // 3. A TZID DUE resolves in its own zone, not the calendar's.
        let event = todo(
            &raw("DUE;TZID=Australia/Sydney:20261120T090000"),
            "personal",
            "prod-1.ics",
            Some("Australia/Sydney"),
        )
        .unwrap();
        assert_eq!(
            event.due,
            Some(EventTime::DateTime("2026-11-19T22:00:00Z".into()))
        );
        // 4. A date DUE stays a date, and COMPLETED stays UTC; Apple Reminders also writes
        //    a date DTSTART beside a date DUE (80 of the owner's to-dos).
        let event = todo(
            &raw("DTSTART;VALUE=DATE:20261119\r\nDUE;VALUE=DATE:20261120\r\nCOMPLETED:20261119T220000Z\r\nSTATUS:COMPLETED"),
            "personal",
            "prod-1.ics",
            Some("Australia/Sydney"),
        )
        .unwrap();
        assert_eq!(event.due, Some(EventTime::Date("2026-11-20".into())));
        assert_eq!(event.completed.as_deref(), Some("2026-11-19T22:00:00Z"));
        // A nonexistent local time (spring forward) refuses that one item.
        assert!(todo(
            &raw("DUE:20261004T023000"),
            "personal",
            "prod-1.ics",
            Some("Australia/Sydney"),
        )
        .is_err());
    }
}
