use crate::{dav, source, time, CalDavClient, DavTransport};
use stagecoach_types::calendar::*;
use std::time::Duration;

const CREATE_READ_BACKOFF_MS: [u64; 3] = [250, 750, 1500];

pub fn allow_delete(event: &Event) -> Result<(), CalendarError> {
    if event.component == Component::Todo {
        return Err(time::invalid("cancel the to-do by updating its status"));
    }
    Ok(())
}

/// Strong server ETag (bare or quoted). Weak tags, `*`, empty values and
/// embedded quotes or line breaks are refused.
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

impl<T: DavTransport> CalDavClient<T> {
    pub(crate) fn checked_current_with(
        &self,
        calendar: &str,
        id: &str,
        expected: &str,
        confirmed: bool,
    ) -> Result<Event, CalendarError> {
        revision(expected)?;
        let expected_norm = dav::normalize_etag(expected);
        let object = self.get_object(calendar, id)?;
        if object
            .revision
            .as_deref()
            .map(dav::normalize_etag)
            .as_deref()
            != Some(expected_norm.as_str())
        {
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

        let object_id = if expected.is_some() || !event.id.trim().is_empty() {
            event.id.clone()
        } else {
            dav::resource_id_for_uid(&event.uid)
        };
        let url = dav::resource_url(&self.home, &event.calendar, &object_id)?;

        let resp = if delete {
            let tag = dav::quoted_etag(expected.unwrap());
            self.transport
                .request("DELETE", url.as_str(), &[("If-Match", &tag)], None)
        } else if let Some(expected) = expected {
            let tag = dav::quoted_etag(expected);
            self.transport.request(
                "PUT",
                url.as_str(),
                &[
                    ("Content-Type", "text/calendar; charset=utf-8"),
                    ("If-Match", &tag),
                ],
                Some(&raw),
            )
        } else {
            self.transport.request(
                "PUT",
                url.as_str(),
                &[
                    ("Content-Type", "text/calendar; charset=utf-8"),
                    ("If-None-Match", "*"),
                ],
                Some(&raw),
            )
        };

        if let Ok(mut cache) = self.todo_cache.lock() {
            cache.remove(&event.calendar);
        }
        let resp =
            match resp {
                Ok(r) if (200..300).contains(&r.status) => r,
                Ok(r) if r.status == 412 => return Err(CalendarError::Conflict(
                    "precondition failed; read the current object before choosing another action"
                        .into(),
                )),
                Ok(r) if r.status == 404 => {
                    return Err(CalendarError::NotFound(
                        "server object is absent; refresh the calendar".into(),
                    ))
                }
                _ => {
                    return Ok(CalendarMutation::Unconfirmed {
                        object_id: expected.map(|_| object_id),
                    })
                }
            };

        if let Some(etag) = &resp.etag {
            self.record_written_etag(&event.calendar, &object_id, etag);
        }

        if delete {
            return match self.get_object(&event.calendar, &object_id) {
                Err(CalendarError::NotFound(_)) => Ok(CalendarMutation::Applied {
                    object_id,
                    event: None,
                }),
                _ => Ok(CalendarMutation::Unconfirmed {
                    object_id: Some(object_id),
                }),
            };
        }

        let mut object = self.get_object(&event.calendar, &object_id);
        if expected.is_none() {
            for delay_ms in CREATE_READ_BACKOFF_MS {
                if !matches!(object, Err(CalendarError::NotFound(_))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(delay_ms));
                object = self.get_object(&event.calendar, &object_id);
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
                if let Some(etag) = &read.revision {
                    self.record_written_etag(&event.calendar, &object_id, etag);
                }
                Ok(CalendarMutation::Applied {
                    object_id,
                    event: Some(read),
                })
            }
            _ => Ok(CalendarMutation::Unconfirmed {
                object_id: Some(object_id),
            }),
        }
    }
}

fn same_fields(read: &Event, expected: &Event) -> bool {
    if read.component != expected.component {
        return false;
    }
    let bounds = |e: &Event| time::event_bounds(e, e.timezone.as_deref()).ok();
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
        for good in ["2b1385244f719df9815065d0e9a352ab0c778524", "\"abc\""] {
            assert!(revision(good).is_ok(), "{good:?}");
        }
        for bad in ["", "\"\"", "*", "W/\"abc\"", "a\"b", "a\nb", "\"a\"b\""] {
            assert!(revision(bad).is_err(), "{bad:?}");
        }
    }
}
