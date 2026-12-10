//! Private source handling for lossless undo and bounded structured edits.
use crate::time;
use stagecoach_types::calendar::*;
use std::io::Cursor;

/// The one canonical spelling of a typed datetime: UTC with a `Z` suffix, whole
/// seconds. One spelling per instant, so a value submitted as `…Z` and the same instant
/// read back as `…+00:00` (or any offset) compare equal. Fractional seconds are left
/// untouched so `precision` refuses them rather than silently truncating them here.
pub(crate) fn canonical(text: &mut String) {
    if let Ok(at) = time::timestamp(text) {
        if at.timestamp_subsec_nanos() == 0 {
            *text = at
                .with_timezone(&chrono::Utc)
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        }
    }
}

/// Match the text representation written to iCalendar before saving a proposal. Datetime
/// spellings are canonicalized to `to_rfc3339` form: a proposal submitted as `…Z` and the
/// same instant read back as `…+00:00` must compare equal, or a normal completion would
/// fail its own read-back and be recorded Unconfirmed. Invalid values are left for
/// `precision` to refuse.
pub fn normalize(event: &mut Event) {
    fn lines(value: &mut String) {
        *value = value.replace("\r\n", "\n").replace('\r', "\n");
    }
    lines(&mut event.title);
    for value in [&mut event.description, &mut event.location]
        .into_iter()
        .flatten()
    {
        lines(value);
    }
    if let Some(name) = event.organizer.as_mut().and_then(|p| p.name.as_mut()) {
        lines(name);
    }
    for value in [&mut event.start, &mut event.end, &mut event.due] {
        if let Some(EventTime::DateTime(text)) = value {
            canonical(text);
        }
    }
    if let Some(done) = &mut event.completed {
        canonical(done);
    }
}
pub fn precision(event: &Event) -> Result<(), CalendarError> {
    for value in [&event.start, &event.end, &event.due] {
        if let Some(EventTime::DateTime(value)) = value {
            if time::timestamp(value)?.timestamp_subsec_nanos() != 0 {
                return Err(time::invalid(
                    "fractional seconds are unsupported; use whole-second times",
                ));
            }
        }
    }
    if let Some(done) = &event.completed {
        let stamp = time::timestamp(done)?;
        if stamp != stamp.with_timezone(&chrono::Utc) || stamp.timestamp_subsec_nanos() != 0 {
            return Err(time::invalid(
                "COMPLETED requires a UTC date-time with whole seconds",
            ));
        }
    }
    if event.priority.is_some_and(|p| p > 9) {
        return Err(time::invalid("PRIORITY must be 0..=9"));
    }
    Ok(())
}

pub fn allowed(event: &Event) -> Result<(), CalendarError> {
    allowed_with(event, false)
}
pub fn allowed_with(event: &Event, confirmed: bool) -> Result<(), CalendarError> {
    if !confirmed && !event.attendees.is_empty() {
        return Err(time::invalid(
            "attendee writes require a single-use human confirmation outside run",
        ));
    }
    if event.recurring || event.recurrence_id.is_some() || event.recurrence.is_some() {
        return Err(time::invalid(
            "recurring series and overrides are read-only; use the calendar client",
        ));
    }
    match event.component {
        Component::Event => {
            if event.due.is_some() || event.completed.is_some() || event.priority.is_some() {
                return Err(time::invalid(
                    "due, completed and priority belong to a to-do; use component:'todo'",
                ));
            }
        }
        Component::Todo => {
            if event.transparency.is_some()
                || event.start.is_some()
                || event.end.is_some()
                || event.busy
            {
                return Err(time::invalid(
                    "a to-do occupies no time: leave busy, transparency, start and end unset",
                ));
            }
        }
    }
    Ok(())
}
pub fn validate(raw: &str, event: &Event) -> Result<(), CalendarError> {
    validate_with(raw, event, false)
}
pub fn validate_with(raw: &str, event: &Event, confirmed: bool) -> Result<(), CalendarError> {
    allowed_with(event, confirmed)?;
    let logical = crate::unfold(raw);
    let mut parser = ical::IcalParser::new(Cursor::new(logical.as_bytes()));
    let calendar = parser
        .next()
        .ok_or_else(|| time::invalid("missing calendar source"))?
        .map_err(|_| time::invalid("invalid calendar source"))?;
    if parser.next().is_some()
        || !calendar.journals.is_empty()
        || !calendar.free_busys.is_empty()
        || (calendar.events.len() + calendar.todos.len()) != 1
        || (!calendar.events.is_empty() && event.component != Component::Event)
        || (!calendar.todos.is_empty() && event.component != Component::Todo)
    {
        return Err(time::invalid(
            "writes require exactly one nonrecurring component of the same kind",
        ));
    }
    if calendar
        .properties
        .iter()
        .any(|p| p.name.eq_ignore_ascii_case("METHOD"))
    {
        return Err(time::invalid(
            "scheduling messages are irreversible and refused",
        ));
    }
    let properties = if calendar.events.is_empty() {
        &calendar.todos[0].properties
    } else {
        &calendar.events[0].properties
    };
    if properties.iter().any(|p| {
        matches!(
            p.name.to_ascii_uppercase().as_str(),
            "RRULE" | "RDATE" | "EXDATE" | "EXRULE" | "RECURRENCE-ID"
        )
    }) {
        return Err(time::invalid(
            "attendees, recurring series and overrides in source are refused",
        ));
    }
    let actual = attendees(raw)?;
    if actual != event.attendees || (!confirmed && !actual.is_empty()) {
        return Err(time::invalid(
            "source attendees must match the confirmed event",
        ));
    }
    let uids: Vec<_> = properties
        .iter()
        .filter(|p| p.name.eq_ignore_ascii_case("UID"))
        .collect();
    if uids.len() != 1 || uids[0].value.as_deref().map(unescape).as_deref() != Some(&event.uid) {
        return Err(time::invalid("source UID must match the event UID"));
    }
    Ok(())
}
pub(crate) fn unescape(value: &str) -> String {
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
fn text(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\r', "")
        .replace('\n', "\\n")
        .replace(';', "\\;")
        .replace(',', "\\,")
}
fn instant(name: &str, value: &EventTime) -> Result<String, CalendarError> {
    Ok(match value {
        EventTime::Date(v) => format!("{name};VALUE=DATE:{}", time::date(v)?.format("%Y%m%d")),
        EventTime::DateTime(v) => format!(
            "{name}:{}",
            time::timestamp(v)?
                .with_timezone(&chrono::Utc)
                .format("%Y%m%dT%H%M%SZ")
        ),
    })
}
/// Patch only editable scalar fields. Preserve unknown properties, zones and alarms.
pub fn render(event: &Event, original: Option<&str>) -> Result<String, CalendarError> {
    render_with(event, original, false)
}
pub fn render_with(
    event: &Event,
    original: Option<&str>,
    confirmed: bool,
) -> Result<String, CalendarError> {
    let mut event = event.clone();
    normalize(&mut event);
    let event = &event;
    precision(event)?;
    allowed_with(event, confirmed)?;
    crate::nonempty(&event.uid)?;
    if event.uid.chars().any(|c| c.is_control()) {
        return Err(time::invalid("UID contains control characters"));
    }
    let mut fields: Vec<String> = vec![
        format!("UID:{}", text(&event.uid)),
        format!("SUMMARY:{}", text(&event.title)),
    ];
    // `Some(original DUE logical text)` when the original object carries a DUE that means
    // the same instant (or date) as the proposed one — then the original line is kept and
    // no DUE is generated. A due that changed, appeared or was cleared regenerates.
    let calendar_zone = event.timezone.as_deref();
    let original_due =
        original.and_then(|raw| crate::todo::due_in(raw, calendar_zone).ok().flatten());
    let same_due = match (&original_due, &event.due) {
        (None, None) => true,
        (Some(EventTime::Date(a)), Some(EventTime::Date(b))) => a == b,
        (Some(EventTime::DateTime(a)), Some(EventTime::DateTime(b))) => {
            matches!((time::timestamp(a), time::timestamp(b)), (Ok(x), Ok(y)) if x == y)
        }
        _ => false,
    };
    let keep_due = if same_due { original_due } else { None };
    match event.component {
        Component::Event => {
            if original.is_none() && event.uid.starts_with("stagecoach-mail-event-") {
                fields.push("CLASS:PRIVATE".into());
            }
            if event
                .status
                .as_deref()
                .is_some_and(|s| !matches!(s, "CONFIRMED" | "TENTATIVE" | "CANCELLED"))
            {
                return Err(time::invalid(
                    "use CONFIRMED, TENTATIVE or CANCELLED event status",
                ));
            }
            // Bounds first: an event without a start and end of one representation is
            // refused before anything else looks at the times.
            let (start, end) = match (&event.start, &event.end) {
                (Some(start), Some(end)) => (start, end),
                _ => return Err(time::invalid("an event needs a start and an end")),
            };
            time::event_bounds(event, event.timezone.as_deref())?;
            let transparency = event.transparency.as_deref().unwrap_or(
                if event.busy || event.status.as_deref() == Some("CANCELLED") {
                    "OPAQUE"
                } else {
                    "TRANSPARENT"
                },
            );
            if !matches!(transparency, "OPAQUE" | "TRANSPARENT")
                || event.busy
                    != (transparency != "TRANSPARENT"
                        && event.status.as_deref() != Some("CANCELLED"))
            {
                return Err(time::invalid(
                    "busy must agree with status and transparency",
                ));
            }
            fields.push(instant("DTSTART", start)?);
            fields.push(instant("DTEND", end)?);
            fields.push(format!("SEQUENCE:{}", event.sequence));
            fields.push(format!("TRANSP:{transparency}"));
        }
        Component::Todo => {
            if event.status.as_deref().is_some_and(|s| {
                !matches!(s, "NEEDS-ACTION" | "IN-PROCESS" | "COMPLETED" | "CANCELLED")
            }) {
                return Err(time::invalid(
                    "use NEEDS-ACTION, IN-PROCESS, COMPLETED or CANCELLED to-do status",
                ));
            }
            // The DUE line is regenerated only when the due changed. An unchanged due
            // keeps the original physical line (see `keep_due` below), so a floating or
            // zoned DUE from the server is never rewritten into another spelling by an
            // edit that did not touch it.
            if let Some(due) = &event.due {
                if keep_due.is_none() {
                    fields.push(instant("DUE", due)?);
                }
            }
            if let Some(priority) = event.priority {
                fields.push(format!("PRIORITY:{priority}"));
            }
            if let Some(done) = &event.completed {
                fields.push(format!(
                    "COMPLETED:{}",
                    time::timestamp(done)?
                        .with_timezone(&chrono::Utc)
                        .format("%Y%m%dT%H%M%SZ")
                ));
            }
            // The two fields state one fact and must agree, whatever direction the write
            // goes: a COMPLETED to-do carries its timestamp, and only a COMPLETED one does
            // (an update that reopens the task clears the timestamp with the status).
            match (event.status.as_deref(), event.completed.as_deref()) {
                (Some("COMPLETED"), Some(_))
                | (None | Some("NEEDS-ACTION" | "IN-PROCESS" | "CANCELLED"), None) => (),
                (Some("COMPLETED"), None) => {
                    return Err(time::invalid(
                        "a COMPLETED to-do needs its completed timestamp",
                    ));
                }
                _ => {
                    return Err(time::invalid(
                        "COMPLETED belongs only to a to-do whose status is COMPLETED",
                    ));
                }
            }
        }
    }
    for (key, value) in [
        ("DESCRIPTION", &event.description),
        ("LOCATION", &event.location),
        ("STATUS", &event.status),
    ] {
        if let Some(value) = value {
            fields.push(format!("{key}:{}", text(value)));
        }
    }
    if let Some(person) = &event.organizer {
        if person.address.chars().any(|c| c.is_control()) {
            return Err(time::invalid(
                "organizer address contains control characters",
            ));
        }
        let name = person
            .name
            .as_ref()
            .map(|n| {
                format!(
                    ";CN=\"{}\"",
                    n.replace('^', "^^")
                        .replace('\n', "^n")
                        .replace('\r', "")
                        .replace('\"', "^'")
                )
            })
            .unwrap_or_default();
        fields.push(format!("ORGANIZER{name}:{}", person.address));
    }
    // Preserve attendee parameters not represented in Event when the list is unchanged.
    let keep_attendees = original
        .map(attendees)
        .transpose()?
        .is_some_and(|a| a == event.attendees);
    if !keep_attendees {
        for attendee in &event.attendees {
            if attendee.address.trim().is_empty()
                || attendee.address.chars().any(|c| c.is_control())
            {
                return Err(time::invalid(
                    "attendee address is empty or contains control characters",
                ));
            }
            let status = match attendee.status.as_deref() {
                Some(status)
                    if !status.is_empty()
                        && status
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-') =>
                {
                    format!(";PARTSTAT={status}")
                }
                Some(_) => return Err(time::invalid("invalid attendee participation status")),
                None => String::new(),
            };
            fields.push(format!("ATTENDEE{status}:{}", attendee.address));
        }
    }
    if original.is_none() {
        fields.push(format!(
            "DTSTAMP:{}",
            chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
        ));
    }
    let (component, replaced): (&str, &[&str]) = match event.component {
        Component::Event => (
            "VEVENT",
            &[
                "UID",
                "SUMMARY",
                "DTSTART",
                "DTEND",
                "DURATION",
                "DESCRIPTION",
                "LOCATION",
                "SEQUENCE",
                "STATUS",
                "TRANSP",
                "ORGANIZER",
            ],
        ),
        Component::Todo => (
            "VTODO",
            &[
                "UID",
                "SUMMARY",
                "DUE",
                "DESCRIPTION",
                "LOCATION",
                "STATUS",
                "PRIORITY",
                "COMPLETED",
                "ORGANIZER",
            ],
        ),
    };
    let seed = original.unwrap_or(match event.component {
        Component::Event => "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//stagecoach//calendar//EN\r\nBEGIN:VEVENT\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        Component::Todo => "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//stagecoach//calendar//EN\r\nBEGIN:VTODO\r\nEND:VTODO\r\nEND:VCALENDAR\r\n",
    });
    // One logical content line = the bytes of the line itself plus every continuation
    // line that folds into it (RFC 5545 3.1). Each logical line remembers its byte span
    // in the seed, so an untouched logical line leaves with exactly the physical bytes,
    // line ending and folding it arrived with; only generated properties are folded.
    let mut physical: Vec<Physical> = Vec::new();
    {
        let bytes = seed.as_bytes();
        let mut at = 0usize;
        while at < bytes.len() {
            let mut end = at;
            while end < bytes.len() && bytes[end] != b'\n' {
                end += 1;
            }
            let mut span_end = end;
            if span_end < bytes.len() {
                span_end += 1; // keep the terminator (CRLF or LF) inside the span
            }
            let mut text_end = end;
            if text_end > at && bytes[text_end - 1] == b'\r' {
                text_end -= 1;
            }
            physical.push(Physical {
                text: &seed[at..text_end],
                bytes: at..span_end,
            });
            at = span_end;
        }
    }
    let mut logical: Vec<(String, usize, usize)> = Vec::new(); // (logical text, first, after)
    {
        let mut text = String::new();
        let mut start = 0usize;
        for (at, line) in physical.iter().enumerate() {
            let continuation = line.text.starts_with([' ', '\t']);
            if continuation && !text.is_empty() {
                text.push_str(&line.text[1..]);
            } else {
                if !text.is_empty() {
                    logical.push((std::mem::take(&mut text), start, at));
                }
                start = at;
                text.push_str(line.text);
            }
        }
        if !text.is_empty() {
            logical.push((text, start, physical.len()));
        }
    }
    // The component delimiter and property names are matched on the logical text, so a
    // folded `BEGIN:VTO\r\n DO` opens the block and a folded `SUM\r\n MARY` is replaced
    // exactly as the parser reads them. A replaced property consumes its whole logical
    // line (continuations included, already one span here); the next logical line is
    // never eaten by the skip.
    let begin = format!("BEGIN:{component}");
    let mut output: Vec<Cow> = Vec::new();
    let mut depth = 0usize;
    for (text, first, after) in &logical {
        let name = text
            .split([':', ';'])
            .next()
            .unwrap_or("")
            .to_ascii_uppercase();
        if text.eq_ignore_ascii_case(&begin) {
            depth = 1;
            output.push(Cow::original(&physical, *first, *after, seed));
            for field in &fields {
                output.push(Cow::Generated(field.clone()));
            }
            continue;
        }
        if depth > 0 && name == "BEGIN" {
            depth += 1;
        }
        let drop = depth == 1
            && ((name == "ATTENDEE" && !keep_attendees)
                || (replaced.contains(&name.as_str())
                    // An unchanged DUE keeps its original line instead of being regenerated.
                    && !(name == "DUE" && keep_due.is_some()))
                // DUE and DURATION are exclusive in a VTODO: a written DUE supersedes it.
                || (name == "DURATION" && component == "VTODO" && event.due.is_some()));
        if depth > 0 && name == "END" {
            depth -= 1;
        }
        if drop {
            continue;
        }
        output.push(Cow::original(&physical, *first, *after, seed));
    }
    // Join without inventing separators: each copied span keeps its own bytes, and
    // generated lines are folded and joined with CRLF.
    let mut raw = String::with_capacity(seed.len() + 256);
    let mut generated: Vec<String> = Vec::new();
    for piece in output {
        match piece {
            Cow::Original(bytes) => {
                flush_folded(&mut raw, &mut generated);
                raw.push_str(&bytes);
            }
            Cow::Generated(line) => generated.push(line),
        }
    }
    flush_folded(&mut raw, &mut generated);
    validate_with(&raw, event, confirmed)?;
    Ok(raw)
}

/// One physical line of the seed: its text without the terminator, and its byte span
/// with the terminator included.
struct Physical<'a> {
    text: &'a str,
    bytes: std::ops::Range<usize>,
}

/// One piece of the rendered object: copied original bytes, or a generated property line.
enum Cow {
    Original(String),
    Generated(String),
}

impl Cow {
    fn original(physical: &[Physical], first: usize, after: usize, seed: &str) -> Self {
        // The span's exact bytes, its own line endings and folding included.
        let from = physical[first].bytes.start;
        let to = physical[after - 1].bytes.end;
        Self::Original(seed[from..to].to_owned())
    }
}

/// Fold generated property lines per RFC 5545 3.1 — at most 75 octets on the first
/// physical line, continuations prefixed with one space — and append each, CRLF-terminated.
fn flush_folded(raw: &mut String, generated: &mut Vec<String>) {
    for line in generated.drain(..) {
        let mut remaining = line.as_str();
        let mut first = true;
        loop {
            let limit = if first { 75 } else { 74 };
            let mut end = remaining.len().min(limit);
            while !remaining.is_char_boundary(end) {
                end -= 1;
            }
            raw.push_str(&remaining[..end]);
            if end == remaining.len() {
                break;
            }
            raw.push_str("\r\n ");
            remaining = &remaining[end..];
            first = false;
        }
        raw.push_str("\r\n");
    }
}

/// Only transport line endings, RFC 5545 line folding and trailing whitespace on a line may differ. Unknown
/// properties must match too: a later writer must never become our undo target.
pub fn equivalent(left: &str, right: &str) -> bool {
    fn unfold(raw: &str) -> String {
        raw.replace("\r\n", "\n")
            .replace("\n ", "")
            .replace("\n\t", "")
            .trim_end_matches('\n')
            .lines()
            // Servers may drop trailing whitespace from a value (some do for SUMMARY).
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
    }
    unfold(left) == unfold(right)
}

fn attendees(raw: &str) -> Result<Vec<Attendee>, CalendarError> {
    let logical = crate::unfold(raw);
    let calendar = ical::IcalParser::new(Cursor::new(logical.as_bytes()))
        .next()
        .ok_or_else(|| time::invalid("missing calendar source"))?
        .map_err(|_| time::invalid("invalid calendar source"))?;
    let component = calendar
        .events
        .first()
        .map(|event| &event.properties)
        .or_else(|| calendar.todos.first().map(|todo| &todo.properties))
        .ok_or_else(|| time::invalid("missing event source"))?;
    component
        .iter()
        .filter(|p| p.name.eq_ignore_ascii_case("ATTENDEE"))
        .map(|p| {
            let address = p
                .value
                .clone()
                .ok_or_else(|| time::invalid("missing attendee address"))?;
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
        .collect()
}

#[cfg(test)]
mod todo_tests {
    use super::*;
    use stagecoach_types::calendar::{Component, Event};

    fn todo() -> Event {
        Event {
            id: String::new(),
            uid: "todo-1".into(),
            recurrence_id: None,
            recurring: false,
            component: Component::Todo,
            timezone: None,
            organizer: None,
            sequence: 0,
            status: None,
            transparency: None,
            calendar: "personal".into(),
            title: "Call the bank".into(),
            start: None,
            end: None,
            due: Some(EventTime::Date("2026-11-20".into())),
            completed: None,
            priority: Some(5),
            location: None,
            description: Some("About the fee".into()),
            attendees: vec![],
            recurrence: None,
            revision: None,
            source: None,
            busy: false,
        }
    }

    #[test]
    fn renders_a_todo_with_due_status_and_priority() {
        let raw = render_with(&todo(), None, false).unwrap();
        assert!(raw.contains("BEGIN:VTODO"));
        assert!(!raw.contains("VEVENT"));
        assert!(raw.contains("SUMMARY:Call the bank"));
        assert!(raw.contains("DUE;VALUE=DATE:20261120"));
        assert!(raw.contains("PRIORITY:5"));
        assert!(!raw.contains("DTSTART"));
        assert!(!raw.contains("TRANSP"));
        validate_with(&raw, &todo(), false).unwrap();
    }

    #[test]
    fn completing_sets_status_and_completed_and_round_trips() {
        let mut done = todo();
        done.status = Some("COMPLETED".into());
        done.completed = Some("2026-11-19T22:00:00+00:00".into());
        let raw = render_with(&done, None, false).unwrap();
        assert!(raw.contains("STATUS:COMPLETED"));
        assert!(raw.contains("COMPLETED:20261119T220000Z"));
        validate_with(&raw, &done, false).unwrap();
    }

    #[test]
    fn completed_without_timestamp_or_wrong_status_is_refused() {
        let mut done = todo();
        done.status = Some("COMPLETED".into());
        assert!(render_with(&done, None, false).is_err());
        let mut stray = todo();
        stray.completed = Some("2026-11-19T22:00:00+00:00".into());
        assert!(render_with(&stray, None, false).is_err());
    }

    #[test]
    fn todo_fields_on_an_event_and_event_fields_on_a_todo_are_refused() {
        let mut wrong = todo();
        wrong.component = Component::Event;
        // An event with todo-only fields and no start/end must fail both bounds and kind checks.
        assert!(render_with(&wrong, None, false).is_err());
        let mut busy_todo = todo();
        busy_todo.busy = true;
        assert!(render_with(&busy_todo, None, false).is_err());
        let mut dated_todo = todo();
        dated_todo.start = Some(EventTime::Date("2026-11-20".into()));
        assert!(render_with(&dated_todo, None, false).is_err());
    }

    #[test]
    fn an_unchanged_source_patch_preserves_unknown_todo_properties() {
        let original = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nX-CALPROP:keep\r\nBEGIN:VTODO\r\nUID:todo-1\r\nSUMMARY:Old title\r\nX-PRIVATE:keep\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\nDUE:20261120T000000Z\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let mut edited = todo();
        edited.due = Some(EventTime::DateTime("2026-11-20T00:00:00+00:00".into()));
        edited.title = "New title".into();
        let raw = render_with(&edited, Some(original), false).unwrap();
        assert!(raw.contains("X-CALPROP:keep"));
        assert!(raw.contains("X-PRIVATE:keep"));
        assert!(raw.contains("TRIGGER:-PT10M"));
        assert!(raw.contains("SUMMARY:New title"));
        assert!(!raw.contains("Old title"));
        assert!(!raw.contains("DTSTART"));
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;
    use stagecoach_types::calendar::{Component, Event};

    fn todo() -> Event {
        Event {
            id: String::new(),
            uid: "todo-r".into(),
            recurrence_id: None,
            recurring: false,
            component: Component::Todo,
            timezone: None,
            organizer: None,
            sequence: 0,
            status: None,
            transparency: None,
            calendar: "cal".into(),
            title: "Review".into(),
            start: None,
            end: None,
            due: Some(EventTime::DateTime("2026-11-20T09:00:00Z".into())),
            completed: None,
            priority: None,
            location: None,
            description: None,
            attendees: vec![],
            recurrence: None,
            revision: None,
            source: None,
            busy: false,
        }
    }

    #[test]
    fn a_z_spelled_completion_round_trips_through_the_written_source() {
        // Finding 1: the default completion timestamp is spelled `Z`; the parser reads
        // UTC back as `+00:00`. Rendering and comparison must agree, or a normal
        // completion fails its own read-back.
        let mut done = todo();
        done.status = Some("COMPLETED".into());
        done.completed = Some("2026-11-19T22:00:00Z".into());
        let raw = render_with(&done, None, false).unwrap();
        assert!(raw.contains("COMPLETED:20261119T220000Z"));
        let read = crate::todo::todo(&raw, "cal", "object.ics", None).unwrap();
        assert_eq!(
            read.completed.as_deref(),
            Some("2026-11-19T22:00:00Z"),
            "both spellings canonicalize to UTC RFC 3339"
        );
        // `normalize` canonicalizes both spellings, and `same_fields` compares instants.
        let mut a = done.clone();
        let mut b = read.clone();
        normalize(&mut a);
        normalize(&mut b);
        assert_eq!(a.completed, b.completed);
        assert_eq!(a.due, b.due);
    }

    #[test]
    fn a_zoned_datetime_due_round_trips_as_the_same_instant() {
        let mut t = todo();
        t.due = Some(EventTime::DateTime("2026-11-20T09:00:00+11:00".into()));
        let raw = render_with(&t, None, false).unwrap();
        let read = crate::todo::todo(&raw, "cal", "o.ics", None).unwrap();
        let mut a = t;
        let mut b = read;
        normalize(&mut a);
        normalize(&mut b);
        assert_eq!(a.due, b.due, "{:?} vs {:?}", a.due, b.due);
    }

    #[test]
    fn status_and_completed_must_agree_in_both_directions() {
        // Finding 7: a non-COMPLETED status with a timestamp is inconsistent.
        for status in ["NEEDS-ACTION", "IN-PROCESS", "CANCELLED"] {
            let mut t = todo();
            t.status = Some(status.into());
            t.completed = Some("2026-11-19T22:00:00Z".into());
            assert!(
                render_with(&t, None, false).is_err(),
                "{status} with a completion timestamp must be refused"
            );
        }
        let mut t = todo();
        t.status = Some("COMPLETED".into());
        assert!(render_with(&t, None, false).is_err(), "no timestamp");
    }

    #[test]
    fn an_update_preserves_untouched_property_bytes_exactly() {
        // Finding 5: only replaced properties are regenerated; everything else keeps its
        // original folding, tabs and line endings byte-for-byte.
        let original = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nX-CALPROP:keep\r\nBEGIN:VTODO\r\nUID:todo-r\r\nSUMMARY:Old title\r\nX-PRIVATE:one\r\n\ttwo\r\nDUE:20261120T090000Z\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;X=1;Y=2:-PT10M\r\n very long continuation with\ttabs\r\nEND:VALARM\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let mut edited = todo();
        edited.title = "New title".into();
        let raw = render_with(&edited, Some(original), false).unwrap();
        assert!(raw.contains("X-CALPROP:keep\r\n"));
        assert!(
            raw.contains("X-PRIVATE:one\r\n\ttwo\r\n"),
            "unknown property folding is untouched: {raw:?}"
        );
        assert!(
            raw.contains("TRIGGER;X=1;Y=2:-PT10M\r\n very long continuation with\ttabs\r\n"),
            "alarm folding is untouched: {raw:?}"
        );
        assert!(raw.contains("SUMMARY:New title"));
        assert!(!raw.contains("Old title"));
    }
}

#[cfg(test)]
mod review2_tests {
    use super::*;
    use stagecoach_types::calendar::{Component, Event};

    fn todo() -> Event {
        Event {
            id: String::new(),
            uid: "todo-r2".into(),
            recurrence_id: None,
            recurring: false,
            component: Component::Todo,
            timezone: None,
            organizer: None,
            sequence: 0,
            status: None,
            transparency: None,
            calendar: "cal".into(),
            title: "Series".into(),
            start: None,
            end: None,
            due: None,
            completed: None,
            priority: None,
            location: None,
            description: None,
            attendees: vec![],
            recurrence: None,
            revision: None,
            source: None,
            busy: false,
        }
    }

    #[test]
    fn a_folded_component_name_opens_the_block_and_edits_apply() {
        // Finding 2: `BEGIN:VTO\r\n DO` is a valid component declaration. The render must
        // recognize it (logical matching), replace SUMMARY, and return a source whose
        // new title is present — never the old one only.
        let original = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTO\r\n DO\r\nUID:todo-r2\r\nSUMMARY:Old title\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let mut edited = todo();
        edited.title = "New title".into();
        let raw = render_with(&edited, Some(original), false).unwrap();
        assert!(raw.contains("SUMMARY:New title"), "{raw}");
        assert!(!raw.contains("Old title"), "{raw}");
        validate_with(&raw, &edited, false).unwrap();
    }

    #[test]
    fn a_folded_property_name_is_replaced_as_one_logical_line() {
        // Finding 2: `SUM\r\n MARY:Old` folds to SUMMARY; replacing it must consume the
        // whole logical property, not leave a duplicate singleton behind.
        let original = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:todo-r2\r\nSUM\r\n MARY:Old title\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let mut edited = todo();
        edited.title = "New title".into();
        let raw = render_with(&edited, Some(original), false).unwrap();
        assert!(raw.contains("SUMMARY:New title"), "{raw}");
        assert_eq!(raw.matches("SUMMARY:").count(), 1, "{raw}");
        assert!(
            !raw.contains("\r\n MARY:Old title"),
            "the folded original is consumed: {raw}"
        );
        validate_with(&raw, &edited, false).unwrap();
    }

    #[test]
    fn untouched_long_lines_and_lf_endings_are_preserved_byte_for_byte() {
        // Findings 2–4: an untouched property over 75 octets keeps its own bytes with no
        // new fold, and LF-only line endings survive an update unchanged.
        let long = format!("X-PRIVATE:{}\r\n", "x".repeat(100));
        let original = format!(
            "BEGIN:VCALENDAR\nVERSION:2.0\n{long}BEGIN:VTODO\nUID:todo-r2\nSUMMARY:Old\nDUE;VALUE=DATE:20261120\nX-NOTE:one\n\ttwo\nEND:VTODO\nEND:VCALENDAR\n"
        );
        let mut edited = todo();
        edited.title = "New".into();
        edited.due = Some(stagecoach_types::calendar::EventTime::Date(
            "2026-11-20".into(),
        ));
        let raw = render_with(&edited, Some(&original), false).unwrap();
        // The long untouched property is byte-identical, unfolded by us.
        assert!(raw.contains(&long), "no fold may be added: {raw}");
        // LF endings survive untouched: the X-NOTE span keeps its LF (and its folded
        // tab), while generated lines (SUMMARY, DUE) end with CRLF.
        assert!(raw.contains("X-NOTE:one\n\ttwo\n"), "{raw}");
        assert!(raw.contains("VERSION:2.0\n"), "{raw}");
        assert!(raw.contains("SUMMARY:New\r\n"), "{raw}");
        // The due did not change, so the original DUE line is kept byte-for-byte —
        // including the LF that followed it in this fixture.
        assert!(raw.contains("DUE;VALUE=DATE:20261120\n"), "{raw}");
        assert!(!raw.contains("DUE;VALUE=DATE:20261120\r\n"), "{raw}");
        validate_with(&raw, &edited, false).unwrap();
    }

    #[test]
    fn a_written_due_supersedes_an_existing_duration() {
        // Review round 3: DUE and DURATION are exclusive in a VTODO. Setting a due on a
        // DTSTART/DURATION task drops the duration; a write without a due keeps it.
        let original = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:todo-r2\r\nSUMMARY:Old\r\nDTSTART:20261120T090000Z\r\nDURATION:PT1H\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let mut edited = todo();
        edited.due = Some(stagecoach_types::calendar::EventTime::DateTime(
            "2026-11-20T11:00:00Z".into(),
        ));
        let raw = render_with(&edited, Some(original), false).unwrap();
        assert!(raw.contains("DUE:20261120T110000Z\r\n"), "{raw}");
        assert!(!raw.contains("DURATION"), "{raw}");
        assert!(raw.contains("DTSTART:20261120T090000Z\r\n"), "{raw}");
        edited.due = None;
        let raw = render_with(&edited, Some(original), false).unwrap();
        assert!(
            raw.contains("DURATION:PT1H\r\n") && !raw.contains("DUE"),
            "{raw}"
        );
    }

    #[test]
    fn generated_lines_fold_with_a_leading_space_on_continuations() {
        // A generated property over 75 octets folds per RFC 5545: continuation lines
        // begin with exactly one space.
        let mut edited = todo();
        edited.title = "雪".repeat(60);
        let raw = render_with(&edited, None, false).unwrap();
        let physical: Vec<&str> = raw.lines().collect();
        let summary = physical
            .iter()
            .position(|l| l.starts_with("SUMMARY:"))
            .expect("the generated summary");
        assert!(physical[summary].len() <= 75);
        let continuation = physical[summary + 1];
        assert!(continuation.starts_with(' '), "{raw}");
        assert!(continuation.len() <= 75, "{raw}");
        // Unfolding the physical lines rebuilds the one logical property.
        let unfolded: String = physical[summary..summary + 2].concat().replacen(" ", "", 1);
        assert!(unfolded.contains(&"雪".repeat(30)), "{raw}");
    }
}

#[cfg(test)]
mod production_tests {
    use super::*;
    use stagecoach_types::calendar::EventTime;

    #[test]
    fn an_unchanged_due_keeps_its_original_line_in_every_shape() {
        for original_line in [
            "DUE:20261120T090000",
            "DUE;TZID=Australia/Sydney:20261120T090000",
            "DUE;VALUE=DATE:20261120",
            "DUE;VALUE=DATE-TIME:20261120T090000",
            "DUE;X-KEEP=one;TZID=America/New_York:20261120T090000",
            "DUE:20261120T090000Z",
            "DUE:20261119T220000+0000",
        ] {
            let original = format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:prod\r\nSUMMARY:Old title\r\n{original_line}\r\nSTATUS:NEEDS-ACTION\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
            );
            // The proposal carries the same due the reader produced for that line, and
            // changes only the title.
            let read =
                crate::todo::todo(&original, "personal", "prod.ics", Some("Australia/Sydney"))
                    .unwrap();
            let mut edited = read.clone();
            edited.title = "New title".into();
            let raw = render_with(&edited, Some(&original), false).unwrap();
            assert!(
                raw.contains(original_line),
                "{original_line:?} kept byte-for-byte: {raw}"
            );
            assert_eq!(
                raw.matches("DUE")
                    .filter(|s| !s.contains("DURATION"))
                    .count(),
                1,
                "{original_line:?}: exactly one DUE line: {raw}"
            );
            assert!(raw.contains("SUMMARY:New title"), "{raw}");
            validate_with(&raw, &edited, false).unwrap();
        }
    }

    #[test]
    fn a_changed_due_regenerates_the_line() {
        let original = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:prod\r\nSUMMARY:Old title\r\nDUE:20261120T090000\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let read =
            crate::todo::todo(original, "personal", "prod.ics", Some("Australia/Sydney")).unwrap();
        let mut edited = read.clone();
        edited.due = Some(EventTime::Date("2026-11-25".into()));
        let raw = render_with(&edited, Some(original), false).unwrap();
        assert!(raw.contains("DUE;VALUE=DATE:20261125"), "{raw}");
        assert!(!raw.contains("DUE:20261120T090000"), "{raw}");
        // Clearing the due drops the line entirely.
        let mut cleared = read;
        cleared.due = None;
        let raw = render_with(&cleared, Some(original), false).unwrap();
        assert!(!raw.contains("DUE"), "{raw}");
    }
}

/// Review findings 2 (round 4): an unrelated edit must never rewrite a DUE it did not
/// touch. The two broken parameter shapes — explicit VALUE=DATE-TIME, and a TZID that
/// follows another parameter — reproduced a rewrite into bare UTC; here both keep the
/// original physical line byte-for-byte.
#[cfg(test)]
mod review4_tests {
    use super::*;
    use stagecoach_types::calendar::Event;

    fn read(original: &str) -> Event {
        crate::todo::todo(original, "personal", "prod.ics", Some("Australia/Sydney")).unwrap()
    }

    #[test]
    fn an_unrelated_edit_never_rewrites_a_parameterized_due() {
        for (line, expected_due) in [
            (
                "DUE;VALUE=DATE-TIME:20261120T090000",
                EventTime::DateTime("2026-11-19T22:00:00Z".into()),
            ),
            (
                "DUE;X-KEEP=one;TZID=America/New_York:20261120T090000",
                EventTime::DateTime("2026-11-20T14:00:00Z".into()),
            ),
        ] {
            let original = format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:prod\r\nSUMMARY:Old title\r\n{line}\r\nSTATUS:NEEDS-ACTION\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
            );
            // The proposal carries exactly the due the reader produced for that line —
            // the same instant, in the canonical spelling — and changes only the title.
            let read = read(&original);
            assert_eq!(read.due, Some(expected_due), "{line}");
            let mut edited = read.clone();
            edited.title = "New title".into();
            let raw = render_with(&edited, Some(&original), false).unwrap();
            assert!(raw.contains(line), "{line:?} kept byte-for-byte: {raw}");
            assert!(raw.contains("SUMMARY:New title"), "{raw}");
            // Nothing else was generated: no second, canonicalized DUE beside the kept one.
            assert!(
                !raw.contains("DUE:2026"),
                "{line:?}: no bare generated DUE beside the kept line: {raw}"
            );
            validate_with(&raw, &edited, false).unwrap();
        }
    }

    #[test]
    fn a_due_that_actually_changed_still_regenerates_in_the_same_shapes() {
        // The mirror case: the value moved, so the line is regenerated (bare UTC) even in
        // the parameter shapes the preservation test keeps.
        for line in [
            "DUE;VALUE=DATE-TIME:20261120T090000",
            "DUE;X-KEEP=one;TZID=America/New_York:20261120T090000",
        ] {
            let original = format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:prod\r\nSUMMARY:Old title\r\n{line}\r\nSTATUS:NEEDS-ACTION\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
            );
            let mut edited = read(&original);
            edited.due = Some(EventTime::Date("2026-11-25".into()));
            let raw = render_with(&edited, Some(&original), false).unwrap();
            assert!(
                raw.contains("DUE;VALUE=DATE:20261125") && !raw.contains(line),
                "{line:?} regenerated: {raw}"
            );
        }
    }

    #[test]
    fn the_shared_reader_reads_a_due_line_exactly_as_the_item_reader_does() {
        // The contract behind the fix: one DUE interpretation for the reader and the
        // unchanged check — every parameter order, explicit kinds and extension
        // parameters included.
        let zone = Some("Australia/Sydney");
        for (line, expected) in [
            (
                "DUE;VALUE=DATE-TIME:20261120T090000",
                Some(EventTime::DateTime("2026-11-19T22:00:00Z".into())),
            ),
            (
                "DUE;TZID=America/New_York;X-KEEP=one:20261120T090000",
                Some(EventTime::DateTime("2026-11-20T14:00:00Z".into())),
            ),
            (
                "DUE;X-KEEP=one;TZID=America/New_York:20261120T090000",
                Some(EventTime::DateTime("2026-11-20T14:00:00Z".into())),
            ),
            (
                "DUE;VALUE=DATE:20261120",
                Some(EventTime::Date("2026-11-20".into())),
            ),
            (
                "DUE:20261120T090000",
                Some(EventTime::DateTime("2026-11-19T22:00:00Z".into())),
            ),
            ("SUMMARY:none", None),
        ] {
            let raw = format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:prod\r\nSUMMARY:Old title\r\n{line}\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
            );
            let item = crate::todo::todo(&raw, "personal", "prod.ics", zone).unwrap();
            assert_eq!(item.due, expected, "{line}");
            assert_eq!(
                crate::todo::due_in(&raw, zone).unwrap(),
                expected,
                "the unchanged-DUE reader agrees with the item reader: {line}"
            );
        }
    }

    #[test]
    fn an_unchanged_due_after_an_unrelated_completion_keeps_its_line() {
        // The production path that made the bug visible: completing a to-do (status and
        // completed only) must leave a parameterized DUE alone.
        let line = "DUE;X-KEEP=one;TZID=America/New_York:20261120T090000";
        let original = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:prod\r\nSUMMARY:Pay the invoice\r\n{line}\r\nSTATUS:NEEDS-ACTION\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
        );
        let mut done = read(&original);
        done.status = Some("COMPLETED".into());
        done.completed = Some("2026-11-19T22:00:00Z".into());
        let raw = render_with(&done, Some(&original), false).unwrap();
        assert!(raw.contains(line), "{raw}");
        assert!(raw.contains("STATUS:COMPLETED"), "{raw}");
        assert!(raw.contains("COMPLETED:20261119T220000Z"), "{raw}");
    }
}

#[cfg(test)]
mod equivalent_tests {
    #[test]
    fn trailing_whitespace_and_folding_are_equivalent_other_changes_are_not() {
        let ours = "BEGIN:VTODO\r\nUID:abc-\r\n def\r\nSUMMARY:Order 42 \r\nEND:VTODO\r\n";
        let server = "BEGIN:VTODO\nUID:\n abc-def\nSUMMARY:Order 42\nEND:VTODO\n";
        assert!(super::equivalent(ours, server));
        assert!(!super::equivalent(
            ours,
            "BEGIN:VTODO\nUID:abc-def\nSUMMARY:Order 43\nEND:VTODO\n"
        ));
    }
}
