//! VEVENT parsing from raw iCalendar sources returned by CalDAV.
use crate::{nonempty, source::unescape, time, todo};
use chrono::Duration;
use ical::parser::ical::component::IcalEvent;
use stagecoach_types::calendar::{
    Attendee, CalendarError, CalendarPerson, Component, Event, EventTime,
};

fn param_value<'a>(params: &'a [(String, Vec<String>)], name: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .and_then(|(_, v)| v.first())
        .map(String::as_str)
}

fn parse_ical_date(raw: &str) -> Result<String, CalendarError> {
    if raw.len() != 8 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(time::invalid("invalid iCalendar DATE value"));
    }
    let formatted = format!("{}-{}-{}", &raw[..4], &raw[4..6], &raw[6..8]);
    time::date(&formatted)?;
    Ok(formatted)
}

fn parse_event_time(
    raw: &str,
    params: &[(String, Vec<String>)],
    calendar_zone: &str,
) -> Result<(EventTime, Option<String>), CalendarError> {
    let value_kind = param_value(params, "VALUE").map(|v| v.to_ascii_uppercase());
    let tzid = param_value(params, "TZID").map(|s| s.trim_matches('"').to_owned());
    let is_date = match value_kind.as_deref() {
        Some("DATE") => true,
        Some("DATE-TIME") => false,
        Some(_) => return Err(time::invalid("unsupported iCalendar time VALUE type")),
        None => raw.len() == 8 && raw.bytes().all(|b| b.is_ascii_digit()),
    };
    if is_date {
        if tzid.is_some() {
            return Err(time::invalid("DATE property cannot carry TZID"));
        }
        return Ok((
            EventTime::Date(parse_ical_date(raw)?),
            Some(calendar_zone.into()),
        ));
    }
    let bytes = raw.as_bytes();
    let has_explicit_offset = bytes.len() == 16 && bytes[15] == b'Z'
        || (bytes.len() == 20 && (bytes[15] == b'+' || bytes[15] == b'-'));
    if !has_explicit_offset && tzid.is_none() {
        return Err(time::invalid(
            "event timezone is unresolved; set an explicit timezone before using availability",
        ));
    }
    let stamp = todo::stamp_text(raw, tzid.as_deref(), None)?;
    let zone = if let Some(tz) = tzid {
        // Validate explicit TZID even when the value had a Z/offset marker.
        time::timezone(&tz)?;
        Some(tz)
    } else {
        Some("UTC".into())
    };
    Ok((EventTime::DateTime(stamp), zone))
}

/// Parse an RFC 5545 DURATION value (e.g. `PT1H30M`, `P1D`, `P2W`).
fn parse_duration(raw: &str) -> Result<Duration, CalendarError> {
    let bad = || time::invalid("invalid iCalendar DURATION value");
    let (neg, rest) = if let Some(s) = raw.strip_prefix('-') {
        (true, s)
    } else if let Some(s) = raw.strip_prefix('+') {
        (false, s)
    } else {
        (false, raw)
    };
    let rest = rest.strip_prefix('P').ok_or_else(bad)?;
    if rest.is_empty() {
        return Err(bad());
    }
    let mut secs: i64 = 0;
    let mut in_time = false;
    let mut saw_part = false;
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'T' {
            if in_time {
                return Err(bad());
            }
            in_time = true;
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start || i >= bytes.len() {
            return Err(bad());
        }
        let n: i64 = rest[start..i].parse().map_err(|_| bad())?;
        let mult = match (in_time, bytes[i]) {
            (false, b'W') => 7 * 86400,
            (false, b'D') => 86400,
            (true, b'H') => 3600,
            (true, b'M') => 60,
            (true, b'S') => 1,
            _ => return Err(bad()),
        };
        secs = secs
            .checked_add(n.checked_mul(mult).ok_or_else(bad)?)
            .ok_or_else(bad)?;
        saw_part = true;
        i += 1;
    }
    if !saw_part {
        return Err(bad());
    }
    if neg {
        secs = secs.checked_neg().ok_or_else(bad)?;
    }
    Ok(Duration::seconds(secs))
}

fn add_duration(start: &EventTime, dur: Duration) -> Result<EventTime, CalendarError> {
    if dur < Duration::zero() {
        return Err(time::invalid("event ends before it starts"));
    }
    match start {
        EventTime::Date(d) => {
            if dur.num_seconds() % 86400 != 0 {
                return Err(time::invalid(
                    "all-day event duration must be a whole number of days",
                ));
            }
            let days = dur.num_days();
            let end = time::date(d)?
                .checked_add_signed(Duration::days(days))
                .ok_or_else(|| time::invalid("event end date out of range"))?;
            Ok(EventTime::Date(end.format("%Y-%m-%d").to_string()))
        }
        EventTime::DateTime(ts) => {
            let at = time::timestamp(ts)?;
            Ok(EventTime::DateTime((at + dur).to_rfc3339()))
        }
    }
}

pub(crate) fn event_item(
    component: &IcalEvent,
    calendar: &str,
    id: &str,
    revision: Option<String>,
    calendar_zone: &str,
    source: Option<String>,
) -> Result<Event, CalendarError> {
    use ical::parser::Component as _;
    let property = |name: &str| component.get_property(name);
    let value = |name: &str| -> Result<Option<String>, CalendarError> {
        Ok(property(name)
            .and_then(|p| p.value.clone())
            .map(|v| unescape(&v)))
    };
    nonempty(calendar)?;
    nonempty(id)?;
    let uid = value("UID")?.ok_or_else(|| time::invalid("VEVENT requires a UID"))?;
    nonempty(&uid)?;

    let dtstart = property("DTSTART")
        .ok_or_else(|| time::invalid("event time is unresolved; inspect the calendar"))?;
    let start_raw = dtstart
        .value
        .as_deref()
        .ok_or_else(|| time::invalid("DTSTART requires a value"))?;
    let (start, start_zone) = parse_event_time(
        start_raw,
        dtstart.params.as_deref().unwrap_or(&[]),
        calendar_zone,
    )?;

    let end = if let Some(dtend) = property("DTEND") {
        let end_raw = dtend
            .value
            .as_deref()
            .ok_or_else(|| time::invalid("DTEND requires a value"))?;
        let (end_time, _) = parse_event_time(
            end_raw,
            dtend.params.as_deref().unwrap_or(&[]),
            calendar_zone,
        )?;
        end_time
    } else if let Some(dur) = property("DURATION") {
        let dur_raw = dur
            .value
            .as_deref()
            .ok_or_else(|| time::invalid("DURATION requires a value"))?;
        add_duration(&start, parse_duration(dur_raw)?)?
    } else {
        // RFC 5545 §3.6.1: DATE without DTEND lasts 1 day; DATE-TIME lasts 0 duration.
        match &start {
            EventTime::Date(_) => add_duration(&start, Duration::days(1))?,
            EventTime::DateTime(_) => start.clone(),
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
            nonempty(&address)?;
            let address = if address.contains(':') {
                address
            } else {
                format!("mailto:{address}")
            };
            let status = p
                .params
                .as_deref()
                .and_then(|ps| param_value(ps, "PARTSTAT"))
                .map(str::to_owned);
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
                .as_deref()
                .and_then(|ps| param_value(ps, "CN"))
                .map(str::to_owned),
        }
    });

    let has_rule = component.properties.iter().any(|p| {
        matches!(
            p.name.to_ascii_uppercase().as_str(),
            "RRULE" | "RDATE" | "EXDATE" | "EXRULE"
        )
    });
    let recurrence_id = property("RECURRENCE-ID")
        .and_then(|p| p.value.clone())
        .map(|v| unescape(&v));
    let recurring = has_rule || recurrence_id.is_some();
    let recurrence = match (has_rule, recurrence_id.as_deref()) {
        (true, None) => Some("recurring series".into()),
        (_, Some(rid)) => Some(format!("RECURRENCE-ID:{rid}")),
        (false, None) => None,
    };

    let status = property("STATUS").and_then(|p| p.value.clone());
    let transparency = property("TRANSP").and_then(|p| p.value.clone());
    let busy =
        transparency.as_deref() != Some("TRANSPARENT") && status.as_deref() != Some("CANCELLED");

    let event = Event {
        id: id.into(),
        uid,
        recurrence_id,
        recurring,
        component: Component::Event,
        timezone: start_zone.or_else(|| Some(calendar_zone.into())),
        organizer,
        sequence: property("SEQUENCE")
            .and_then(|p| p.value.as_deref())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0),
        status,
        transparency,
        calendar: calendar.into(),
        title: value("SUMMARY")?.unwrap_or_default(),
        start: Some(start),
        end: Some(end),
        due: None,
        completed: None,
        priority: None,
        location: value("LOCATION")?.filter(|s| !s.is_empty()),
        description: value("DESCRIPTION")?.filter(|s| !s.is_empty()),
        attendees,
        recurrence,
        revision,
        source,
        busy,
    };
    time::event_bounds(&event, Some(calendar_zone))?;
    Ok(event)
}

pub fn vevents(
    raw: &str,
    calendar: &str,
    id: &str,
    revision: Option<String>,
    calendar_zone: &str,
    keep_source: bool,
) -> Result<Vec<Event>, CalendarError> {
    let cal = todo::calendar_object(raw)?;
    if !cal.todos.is_empty() || !cal.journals.is_empty() {
        return Err(time::invalid(
            "object mixes components; only VEVENT and VTODO are understood",
        ));
    }
    if cal.events.is_empty() {
        return Err(time::invalid("object holds no VEVENT"));
    }
    vevents_parsed(
        &cal,
        raw,
        calendar,
        id,
        revision,
        calendar_zone,
        keep_source,
    )
}

/// [`vevents`] over an object the caller already parsed (see [`todo::calendar_object`]).
/// The caller has checked that the object holds VEVENTs and nothing else.
pub(crate) fn vevents_parsed(
    cal: &ical::parser::ical::component::IcalCalendar,
    raw: &str,
    calendar: &str,
    id: &str,
    revision: Option<String>,
    calendar_zone: &str,
    keep_source: bool,
) -> Result<Vec<Event>, CalendarError> {
    let src = keep_source.then(|| raw.to_owned());
    cal.events
        .iter()
        .map(|ev| {
            event_item(
                ev,
                calendar,
                id,
                revision.clone(),
                calendar_zone,
                src.clone(),
            )
        })
        .collect()
}
