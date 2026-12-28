//! VTODO parsing from raw iCalendar sources, read through the component-agnostic item API.
use crate::{nonempty, source::unescape, time};
use stagecoach_types::calendar::{
    Attendee, CalendarError, CalendarPerson, Component, Event, EventTime,
};
use std::io::Cursor;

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
    todo_parsed(&object(raw)?, raw, calendar, id, zone)
}

/// [`todo`] over an object the caller already parsed (see [`calendar_object`]).
pub(crate) fn todo_parsed(
    object: &Parsed,
    raw: &str,
    calendar: &str,
    id: &str,
    zone: Option<&str>,
) -> Result<Event, CalendarError> {
    nonempty(calendar)?;
    nonempty(id)?;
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
    overrides_parsed(&object(raw)?, calendar, zone)
}

/// [`overrides`] over an object the caller already parsed (see [`calendar_object`]).
pub(crate) fn overrides_parsed(
    object: &Parsed,
    calendar: &str,
    zone: Option<&str>,
) -> Result<Vec<Event>, CalendarError> {
    let master = master(&object.todos)?;
    let mut rest = Vec::new();
    for (at, component) in object.todos.iter().enumerate() {
        if at == master {
            continue;
        }
        let mut event = todo_item(component, calendar, zone)?;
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

/// One parsed iCalendar object: what its components are, and the ETag a test transport
/// may carry as a property.
pub(crate) struct Parsed {
    todos: Vec<ical::parser::ical::component::IcalTodo>,
    events: usize,
    journals: usize,
    revision: Option<String>,
}

impl From<ical::parser::ical::component::IcalCalendar> for Parsed {
    fn from(calendar: ical::parser::ical::component::IcalCalendar) -> Self {
        Self {
            todos: calendar.todos,
            events: calendar.events.len(),
            journals: calendar.journals.len(),
            revision: calendar
                .properties
                .iter()
                .find(|p| {
                    p.name.eq_ignore_ascii_case("ETAG") || p.name.eq_ignore_ascii_case("X-ETAG")
                })
                .and_then(|p| p.value.clone()),
        }
    }
}

/// Whether a parsed object is a readable VEVENT or VJOURNAL: a to-do census skips it
/// without counting it unreadable.
pub(crate) fn is_known_non_todo(calendar: &ical::parser::ical::component::IcalCalendar) -> bool {
    use ical::parser::Component as _;
    calendar.todos.is_empty()
        && !(calendar.events.is_empty() && calendar.journals.is_empty())
        && calendar
            .events
            .iter()
            .map(|e| e.get_property("UID"))
            .chain(calendar.journals.iter().map(|j| j.get_property("UID")))
            .all(|p| {
                p.and_then(|p| p.value.as_deref())
                    .is_some_and(|uid| !uid.trim().is_empty())
            })
}

pub(super) fn calendar_object(
    raw: &str,
) -> Result<ical::parser::ical::component::IcalCalendar, CalendarError> {
    let logical = crate::unfold(raw);
    let mut parser = ical::IcalParser::new(Cursor::new(logical.as_bytes()));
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
    Ok(calendar_object(raw)?.into())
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
        // A VTODO has no TRANSP and occupies no time. The zone its floating times (a DUE
        // without TZID) are read in is the calendar's own, recorded so a renderer comparing
        // an unchanged DUE resolves the original exactly as the reader did.
        timezone: zone.map(str::to_owned),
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
    // The same canonical spelling writes apply, so a submitted `Z` and a read-back
    // `+00:00` compare equal.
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

#[cfg(test)]
mod tests {
    use super::*;
    use stagecoach_types::calendar::Component;

    const RAW: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VTODO\r\nUID:todo-1\r\nSUMMARY:Call the bank\r\nDUE;VALUE=DATE:20261120\r\nSTATUS:NEEDS-ACTION\r\nPRIORITY:5\r\nDESCRIPTION:About the fee\r\nX-PRIVATE:keep\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";

    #[test]
    fn folded_text_preserves_spaces_before_continuations() {
        // ical trims each physical line before unfolding. Unfold first so meaningful
        // spaces at transport boundaries survive in titles, notes and reference IDs.
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:folded\r\nSUMMARY:Review \r\n next step\r\nDESCRIPTION:Owner notes\\n\\nStagecoach-ID: \r\n m_0123456789abcdef0123456789abcdef\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        for raw in [
            raw.to_owned(),
            raw.replace("\r\n", "\n"),
            raw.replace("\r\n ", "\r\n\t"),
        ] {
            let item = todo(&raw, "tasks", "folded.ics", Some("UTC")).unwrap();
            assert_eq!(item.source.as_deref(), Some(raw.as_str()));
            assert_eq!(item.title, "Review next step");
            assert_eq!(
                item.description.as_deref(),
                Some("Owner notes\n\nStagecoach-ID: m_0123456789abcdef0123456789abcdef")
            );
        }
    }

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
    fn mixed_or_empty_objects_are_refused_and_series_are_readable() {
        // Mixing kinds, or no component at all, is a read error.
        for raw in [
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:e\r\nEND:VEVENT\r\nBEGIN:VTODO\r\nUID:t\r\nEND:VTODO\r\nEND:VCALENDAR\r\n",
            "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n",
        ] {
            assert!(todo(raw, "c", "i", None).is_err(), "{raw:?}");
        }
        // A recurring to-do is read-only, marked by its RRULE alone or by a master
        // plus its RECURRENCE-ID override (one readable series; the write gate lives in
        // the mutation path).
        for series in [
            "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:series\r\nSUMMARY:Water the plants\r\nRRULE:FREQ=DAILY\r\nEND:VTODO\r\nEND:VCALENDAR\r\n",
            "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:series\r\nSUMMARY:Water the plants\r\nRRULE:FREQ=DAILY\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:series\r\nSUMMARY:Water the plants (late)\r\nRECURRENCE-ID:20261121T090000Z\r\nEND:VTODO\r\nEND:VCALENDAR\r\n",
        ] {
            let event = todo(series, "c", "i", None).unwrap();
            assert!(event.recurring, "{series:?}");
            assert!(event.recurrence.is_some(), "{series:?}");
            assert_eq!(event.uid, "series");
            assert_eq!(event.title, "Water the plants");
        }
        // Unrelated VTODOs in one object are still refused: they are not a series.
        let unrelated = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:a\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:b\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        assert!(todo(unrelated, "c", "i", None).is_err());
    }

    #[test]
    fn malformed_date_text_is_an_error_never_a_panic() {
        // Multi-byte characters and short values must not slice a boundary. Reads run
        // under the calendar mutex, so a panic would poison it.
        for line in [
            "DUE:1234567\u{e9}T090000Z",
            "DUE:1234567",
            "DUE:2026112\u{e9}T090000Z",
            "DUE:20261120T09000Z",
            "DUE:20261120T09\u{e9}000Z",
            "COMPLETED:1234567\u{e9}T090000Z",
            "DUE:20261320T090000Z",
        ] {
            let result = std::panic::catch_unwind(|| todo(&raw(line), "c", "i", None));
            assert!(
                matches!(result, Ok(Err(_))),
                "{line:?} must be a refusal, not a panic"
            );
        }
    }

    fn raw(body: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:prod-1\r\nSUMMARY:Pay the water bill\r\n{body}\r\nSTATUS:NEEDS-ACTION\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
        )
    }
    const SYDNEY: Option<&str> = Some("Australia/Sydney");
    fn utc(text: &str) -> Option<EventTime> {
        Some(EventTime::DateTime(text.into()))
    }

    #[test]
    fn every_real_due_shape_reads_in_the_calendar_zone_through_one_reader() {
        // (property lines, calendar zone, typed DUE). A floating DUE is local time in
        // the configured zone; a TZID DUE resolves in its own zone; an explicit offset
        // beside a TZID wins; a date stays a date; an unknown zone, a DST gap or no
        // zone at all refuses that one item. The item reader and the shared
        // unchanged-DUE reader (`due_in`) agree on every line.
        for (body, zone, expected) in [
            ("DUE:20261120T090000", None, Err(())),
            ("DUE:20261120T090000", SYDNEY, Ok(utc("2026-11-19T22:00:00Z"))),
            (
                "DTSTART:20261120T090000\r\nDUE;VALUE=DATE:20261120",
                SYDNEY,
                Ok(Some(EventTime::Date("2026-11-20".into()))),
            ),
            ("DTSTART:20261120T090000", SYDNEY, Ok(None)),
            ("DUE;TZID=Australia/Sydney:20261120T090000", None, Ok(utc("2026-11-19T22:00:00Z"))),
            ("DUE;TZID=Australia/Sydney:20261120T090000", SYDNEY, Ok(utc("2026-11-19T22:00:00Z"))),
            ("DUE;TZID=Pacific/Auckland:20261120T090000", SYDNEY, Ok(utc("2026-11-19T20:00:00Z"))),
            ("DUE;TZID=Mars/Olympus:20261120T090000", SYDNEY, Err(())),
            ("DUE;TZID=Australia/Sydney:20261120T090000Z", SYDNEY, Ok(utc("2026-11-20T09:00:00Z"))),
            ("DTSTART:20261120T090000\r\nDUE:20261121T170000", SYDNEY, Ok(utc("2026-11-21T06:00:00Z"))),
            (
                "DTSTART;VALUE=DATE:20261119\r\nDUE;VALUE=DATE:20261120\r\nCOMPLETED:20261119T220000Z\r\nSTATUS:COMPLETED",
                SYDNEY,
                Ok(Some(EventTime::Date("2026-11-20".into()))),
            ),
            ("DUE:20261004T023000", SYDNEY, Err(())),
            ("DUE;VALUE=DATE-TIME:20261120T090000", SYDNEY, Ok(utc("2026-11-19T22:00:00Z"))),
            ("DUE;TZID=America/New_York;X-KEEP=one:20261120T090000", SYDNEY, Ok(utc("2026-11-20T14:00:00Z"))),
            ("DUE;X-KEEP=one;TZID=America/New_York:20261120T090000", SYDNEY, Ok(utc("2026-11-20T14:00:00Z"))),
            ("DUE;VALUE=DATE:20261120", SYDNEY, Ok(Some(EventTime::Date("2026-11-20".into())))),
            ("SUMMARY:none", SYDNEY, Ok(None)),
        ] {
            let source = raw(body);
            let item = todo(&source, "personal", "prod-1.ics", zone);
            match expected {
                Err(()) => assert!(item.is_err(), "{body}"),
                Ok(expected) => {
                    let item = item.unwrap_or_else(|e| panic!("{body}: {e}"));
                    assert_eq!(item.due, expected, "{body}");
                    assert_eq!(item.start, None, "{body}: a to-do carries no start");
                    assert_eq!(due_in(&source, zone).unwrap(), expected, "{body}");
                    if body.contains("STATUS:COMPLETED") {
                        assert_eq!(item.completed.as_deref(), Some("2026-11-19T22:00:00Z"), "{body}");
                        assert_eq!(item.status.as_deref(), Some("COMPLETED"), "{body}");
                    }
                }
            }
        }
    }
}
