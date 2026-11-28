use crate::{nonempty, time};
use serde::Deserialize;
use stagecoach_types::calendar::{
    Attendee, CalendarError, CalendarPerson, Component, Event, EventTime,
};

/// Structured upstream fields represented by the shared calendar contract.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Row {
    pub id: String,
    pub uid: String,
    summary: String,
    description: String,
    location: String,
    all_day: bool,
    starts_at: Option<String>,
    ends_at: Option<String>,
    time_zone: Option<String>,
    zone_assumed: bool,
    recurring: bool,
    pub recurrence_id: Option<String>,
    etag: Option<String>,
    status: Option<String>,
    transparency: Option<String>,
    attendees: Vec<Person>,
    organizer: Option<Person>,
    sequence: u32,
}
#[derive(Deserialize)]
struct Person {
    email: String,
    #[serde(default)]
    partstat: String,
    name: Option<String>,
}
impl Row {
    pub fn event(
        self,
        calendar: &str,
        zone: &str,
        source: Option<String>,
    ) -> Result<Event, CalendarError> {
        nonempty(&self.id)?;
        nonempty(&self.uid)?;
        if self.zone_assumed || (!self.all_day && self.time_zone.is_none()) {
            return Err(time::invalid(
                "event timezone is unresolved; set an explicit timezone before using availability",
            ));
        }
        let convert = |value: Option<String>| -> Result<EventTime, CalendarError> {
            let value = value
                .ok_or_else(|| time::invalid("event time is unresolved; inspect the calendar"))?;
            if self.all_day {
                time::date(&value)?;
                Ok(EventTime::Date(value))
            } else {
                chrono::DateTime::parse_from_rfc3339(&value).map_err(|_| {
                    time::invalid("event timestamp requires an explicit UTC offset")
                })?;
                Ok(EventTime::DateTime(value))
            }
        };
        let recurrence = match (self.recurring, self.recurrence_id.clone()) {
            (_, Some(id)) => Some(format!("RECURRENCE-ID:{id}")),
            (true, None) => Some("recurring series".into()),
            (false, None) => None,
        };
        let event = Event {
            id: self.id,
            uid: self.uid,
            recurrence_id: self.recurrence_id,
            recurring: self.recurring,
            component: Component::Event,
            timezone: self.time_zone.or_else(|| Some(zone.into())),
            organizer: self.organizer.map(|p| CalendarPerson {
                address: if p.email.contains(':') {
                    p.email
                } else {
                    format!("mailto:{}", p.email)
                },
                name: p.name,
            }),
            sequence: self.sequence,
            status: self.status.clone(),
            transparency: self.transparency.clone(),
            calendar: calendar.into(),
            title: self.summary,
            start: Some(convert(self.starts_at)?),
            end: Some(convert(self.ends_at)?),
            due: None,
            completed: None,
            priority: None,
            location: (!self.location.is_empty()).then_some(self.location),
            description: (!self.description.is_empty()).then_some(self.description),
            attendees: self
                .attendees
                .into_iter()
                .map(|p| {
                    nonempty(&p.email)?;
                    Ok(Attendee {
                        address: if p.email.contains(':') {
                            p.email
                        } else {
                            format!("mailto:{}", p.email)
                        },
                        status: Some(p.partstat),
                    })
                })
                .collect::<Result<_, CalendarError>>()?,
            recurrence,
            revision: self.etag,
            source,
            busy: self.transparency.as_deref() != Some("TRANSPARENT")
                && self.status.as_deref() != Some("CANCELLED"),
        };
        time::event_bounds(&event, Some(zone))?;
        Ok(event)
    }
}
