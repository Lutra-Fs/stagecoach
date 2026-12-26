use crate::{source, time, Calendula, CommandRunner};
use serde::Deserialize;
use stagecoach_types::calendar::*;
use std::time::Duration;

const CREATE_READ_BACKOFF_MS: [u64; 3] = [500, 1500, 3000];

pub(crate) fn failure(bytes: &[u8]) -> CalendarError {
    let value: serde_json::Value = serde_json::from_slice(bytes).unwrap_or_default();
    let code = value["code"].as_str();
    let messages = value["error"].as_str().into_iter().chain(
        value["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str()),
    );
    // Pinned io-webdav 0.8 has no CalDAV error codes: match only its anchored
    // source-chain messages, never arbitrary diagnostics or echoed event text.
    let mut conflict = matches!(code, Some("precondition-failed" | "item-duplicate"));
    let mut missing = false;
    for message in messages {
        conflict |= message == "WebDAV server returned HTTP 412"
            || message.starts_with("WebDAV server returned HTTP 412:")
            || message
                .starts_with("WebDAV collection already holds a resource with the same UID (HTTP ");
        missing |= message == "WebDAV server returned HTTP 404"
            || message.starts_with("WebDAV server returned HTTP 404:");
    }
    if conflict {
        CalendarError::Conflict(
            "precondition failed; read the current object before choosing another action".into(),
        )
    } else if missing {
        CalendarError::NotFound("server object is absent; refresh the calendar".into())
    } else {
        CalendarError::Service("calendula failed; inspect the calendar before retrying".into())
    }
}
pub fn allow_delete(event: &Event) -> Result<(), CalendarError> {
    if event.component == Component::Todo {
        return Err(time::invalid("cancel the to-do by updating its status"));
    }
    Ok(())
}

/// A strong server ETag as calendula reports it: calendula strips the quotes when
/// reading and adds them back when sending `--if-match`, so the bare form is the
/// normal one; an already-quoted strong tag is accepted too. Weak tags, `*`, empty
/// values and embedded quotes or line breaks are refused.
pub fn revision(value: &str) -> Result<(), CalendarError> {
    let inner = match value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        Some(inner) => inner,
        None => value,
    };
    if inner.is_empty()
        || value == "*"
        || value.starts_with("W/")
        || inner.contains(['"', '\r', '\n'])
    {
        return Err(time::invalid(
            "a single strong server ETag is required; read the object again",
        ));
    }
    Ok(())
}
pub fn single_with(object: CalendarObject, confirmed: bool) -> Result<Event, CalendarError> {
    if object.events.len() != 1 {
        return Err(time::invalid(
            "recurring series and multi-component writes are refused",
        ));
    }
    let mut event = object.events.into_iter().next().unwrap();
    event.source = object.source;
    source::allowed_with(&event, confirmed)?;
    source::validate_with(
        event
            .source
            .as_deref()
            .ok_or_else(|| time::invalid("missing private undo source"))?,
        &event,
        confirmed,
    )?;
    Ok(event)
}
impl<R: CommandRunner> Calendula<R> {
    pub(crate) fn checked_current_with(
        &self,
        calendar: &str,
        id: &str,
        expected: &str,
        confirmed: bool,
    ) -> Result<Event, CalendarError> {
        revision(expected)?;
        let object = self.get_object(calendar, id)?;
        if object.revision.as_deref() != Some(expected) {
            return Err(CalendarError::Conflict(
                "object changed; read it again".into(),
            ));
        }
        single_with(object, confirmed)
    }
    pub(crate) fn mutate_with(
        &self,
        event: &Event,
        expected: Option<&str>,
        delete: bool,
        confirmed: bool,
    ) -> Result<CalendarMutation, CalendarError> {
        if delete {
            allow_delete(event)?;
        }
        let mut event = event.clone();
        source::normalize(&mut event);
        let event = &event;
        if !delete {
            source::precision(event)?;
            if matches!(event.start, Some(EventTime::Date(_)))
                && event.timezone.as_deref() != Some(self.config.timezone.as_str())
            {
                return Err(time::invalid(&format!(
                    "all-day writes require the configured calendar timezone {}; refresh the event or use that timezone",
                    self.config.timezone
                )));
            }
            // A dated to-do's DUE is a floating date: the server reads it in the calendar's
            // own zone, which for this adapter is the configured one, and the to-do reader
            // records exactly that zone on the item (`timezone`). A to-do carries no date-only
            // `start`, so the check above never reaches it and nothing further is needed here.
        }
        crate::nonempty(&event.calendar)?;
        source::allowed_with(event, confirmed)?;
        let current = if let Some(expected) = expected {
            revision(expected)?;
            if delete {
                None
            } else {
                Some(self.checked_current_with(&event.calendar, &event.id, expected, confirmed)?)
            }
        } else {
            None
        };
        if current.as_ref().is_some_and(|old| old.uid != event.uid) {
            return Err(time::invalid("updates cannot change UID"));
        }
        let raw = match &event.source {
            Some(raw) => raw.clone(),
            None => source::render_with(
                event,
                current.as_ref().and_then(|e| e.source.as_deref()),
                confirmed,
            )?,
        };
        source::validate_with(&raw, event, confirmed)?;
        let verb = if delete {
            "delete"
        } else if expected.is_some() {
            "update"
        } else {
            "create"
        };
        let mut args = vec![
            if event.component == Component::Todo || verb == "update" {
                "item".into()
            } else {
                "event".into()
            },
            verb.into(),
            format!("--calendar={}", event.calendar),
        ];
        if let Some(expected) = expected {
            args.push(format!("--if-match={expected}"));
        }
        args.push("--".into());
        if expected.is_some() {
            args.push(event.id.clone());
        }
        if !delete {
            args.push(raw.clone());
        }
        #[derive(Deserialize)]
        struct Receipt {
            id: String,
            #[serde(default)]
            queued: bool,
        }
        let native = expected
            .filter(|_| !delete && event.component == Component::Todo)
            .and_then(|tag| self.todo_put.as_ref()?.put(event, tag, &raw))
            .map(|r| {
                r.map(|()| Receipt {
                    id: event.id.clone(),
                    queued: false,
                })
            });
        let receipt: Receipt = match native.unwrap_or_else(|| self.command(args)) {
            Ok(r) => r,
            Err(e @ CalendarError::Conflict(_)) => return Err(e),
            Err(_) => {
                return Ok(CalendarMutation::Unconfirmed {
                    object_id: expected.map(|_| event.id.clone()),
                })
            }
        };
        if receipt.id.is_empty() || (expected.is_some() && receipt.id != event.id) {
            return Ok(CalendarMutation::Unconfirmed { object_id: None });
        }
        if receipt.queued {
            return Ok(CalendarMutation::Queued {
                object_id: receipt.id,
            });
        }
        if delete {
            return match self.get_object(&event.calendar, &receipt.id) {
                Err(CalendarError::NotFound(_)) => Ok(CalendarMutation::Applied {
                    object_id: receipt.id,
                    event: None,
                }),
                _ => Ok(CalendarMutation::Unconfirmed {
                    object_id: Some(receipt.id),
                }),
            };
        }
        let mut object = self.get_object(&event.calendar, &receipt.id);
        if expected.is_none() {
            // A newly assigned id can return 404 until the server exposes the object.
            for delay_ms in CREATE_READ_BACKOFF_MS {
                if !matches!(object, Err(CalendarError::NotFound(_))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(delay_ms));
                object = self.get_object(&event.calendar, &receipt.id);
            }
        }
        match object.and_then(|object| single_with(object, confirmed)) {
            Ok(read)
                if read.uid == event.uid
                    && read
                        .revision
                        .as_deref()
                        .is_some_and(|r| revision(r).is_ok())
                    && same_fields(&read, event)
                    && read
                        .source
                        .as_deref()
                        .is_some_and(|s| source::equivalent(s, &raw)) =>
            {
                Ok(CalendarMutation::Applied {
                    object_id: receipt.id,
                    event: Some(read),
                })
            }
            _ => Ok(CalendarMutation::Unconfirmed {
                object_id: Some(receipt.id),
            }),
        }
    }
}

fn same_fields(read: &Event, expected: &Event) -> bool {
    if read.component != expected.component {
        return false;
    }
    // CLI rows collapse empty optional text to None; the full source must still match.
    let bounds = |e: &Event| time::event_bounds(e, e.timezone.as_deref()).ok();
    // Date-times compared as instants, dates as dates: a value submitted as `…Z` and read
    // back as `…+00:00` is the same to-do, and a date is never silently a datetime.
    let same_time = |a: &Option<EventTime>, b: &Option<EventTime>| match (a, b) {
        (None, None) => true,
        (Some(EventTime::Date(x)), Some(EventTime::Date(y))) => x == y,
        (Some(EventTime::DateTime(x)), Some(EventTime::DateTime(y))) => {
            match (time::timestamp(x), time::timestamp(y)) {
                (Ok(a), Ok(b)) => a == b,
                _ => false,
            }
        }
        _ => false,
    };
    let same_completed = |a: &Option<String>, b: &Option<String>| match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => match (time::timestamp(x), time::timestamp(y)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        },
        (None, Some(_)) | (Some(_), None) => false,
    };
    match expected.component {
        Component::Event => {
            read.title == expected.title
                && bounds(read).is_some()
                && bounds(read) == bounds(expected)
                && read.location.as_deref().unwrap_or_default()
                    == expected.location.as_deref().unwrap_or_default()
                && read.description.as_deref().unwrap_or_default()
                    == expected.description.as_deref().unwrap_or_default()
                && read.busy == expected.busy
                && read.sequence == expected.sequence
                && read.organizer == expected.organizer
                && read.attendees == expected.attendees
        }
        Component::Todo => {
            read.title == expected.title
                && same_time(&read.due, &expected.due)
                && same_completed(&read.completed, &expected.completed)
                && read.priority == expected.priority
                && read.status == expected.status
                && read.location.as_deref().unwrap_or_default()
                    == expected.location.as_deref().unwrap_or_default()
                && read.description.as_deref().unwrap_or_default()
                    == expected.description.as_deref().unwrap_or_default()
                && read.organizer == expected.organizer
                && read.attendees == expected.attendees
        }
    }
}

#[cfg(test)]
mod revision_tests {
    use super::revision;

    #[test]
    fn the_atomic_gate_accepts_only_strong_tags() {
        // Bare or quoted strong ETags; never a weak, wildcard, empty or malformed one.
        for good in ["2b1385244f719df9815065d0e9a352ab0c778524", "\"abc\""] {
            assert!(revision(good).is_ok(), "{good:?}");
        }
        for bad in ["", "\"\"", "*", "W/\"abc\"", "a\"b", "a\nb", "\"a\"b\""] {
            assert!(revision(bad).is_err(), "{bad:?}");
        }
    }
}
