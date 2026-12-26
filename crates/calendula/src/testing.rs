//! Shared in-memory calendar fixture backend. No processes or network services.
use crate::time;
use stagecoach_types::calendar::*;
use std::collections::HashSet;

pub type CalendarHook = Box<dyn FnOnce(&FakeCalendar) + Send>;

pub struct FakeCalendar {
    pub calendars: Vec<Calendar>,
    pub events: std::cell::RefCell<Vec<Event>>,
    revision: std::cell::Cell<u64>,
    pub panic_after_write: std::cell::Cell<bool>,
    pub next_mutation: std::cell::RefCell<Option<Result<CalendarMutation, CalendarError>>>,
    pub failing: bool,
    /// Server object ids the census reports as unreadable (a corrupt item on the server).
    pub unreadable_todos: Vec<String>,
    pub unavailable_todo_list: Option<String>,
    pub before_delete: std::cell::RefCell<Option<CalendarHook>>,
    pub after_todo_read: std::cell::RefCell<Option<CalendarHook>>,
    pub todo_reads: std::cell::RefCell<Vec<String>>,
    pub calendar_reads: std::cell::Cell<usize>,
    pub event_uid_reads: std::cell::RefCell<Vec<String>>,
}
impl FakeCalendar {
    pub fn new(calendars: Vec<Calendar>, events: Vec<Event>) -> Self {
        Self {
            calendars,
            events: std::cell::RefCell::new(events),
            revision: std::cell::Cell::new(0),
            panic_after_write: std::cell::Cell::new(false),
            next_mutation: std::cell::RefCell::new(None),
            failing: false,
            unreadable_todos: Vec::new(),
            unavailable_todo_list: None,
            before_delete: Default::default(),
            after_todo_read: Default::default(),
            todo_reads: Default::default(),
            calendar_reads: Default::default(),
            event_uid_reads: Default::default(),
        }
    }
    fn check(&self) -> Result<(), CalendarError> {
        if self.failing {
            Err(CalendarError::Service("fixture outage".into()))
        } else {
            Ok(())
        }
    }
}
impl CalendarBackend for FakeCalendar {
    fn calendars(&self) -> Result<Vec<Calendar>, CalendarError> {
        self.calendar_reads.set(self.calendar_reads.get() + 1);
        self.check()?;
        Ok(self.calendars.clone())
    }
    fn has_event_uid(&self, calendar: &str, uid: &str) -> Result<bool, CalendarError> {
        self.check()?;
        Ok(self
            .events
            .borrow()
            .iter()
            .any(|e| e.calendar == calendar && e.uid == uid && e.component == Component::Event))
    }
    fn event_uids(&self, calendar: &str) -> Result<HashSet<String>, CalendarError> {
        self.event_uid_reads.borrow_mut().push(calendar.to_owned());
        self.check()?;
        Ok(self
            .events
            .borrow()
            .iter()
            .filter(|e| e.calendar == calendar && e.component == Component::Event)
            .map(|e| e.uid.clone())
            .collect())
    }
    fn events(&self, calendar: &str, from: &str, to: &str) -> Result<Vec<Event>, CalendarError> {
        self.check()?;
        let cal = self
            .calendars
            .iter()
            .find(|c| c.id == calendar)
            .ok_or_else(|| CalendarError::NotFound("calendar".into()))?;
        let (from, to) = time::range(from, to)?;
        let mut found = Vec::new();
        for event in self
            .events
            .borrow()
            .iter()
            .filter(|e| e.calendar == calendar && e.component == Component::Event)
        {
            if event.recurring || event.recurrence_id.is_some() || event.recurrence.is_some() {
                return Err(time::invalid("fixture recurrence is not expanded"));
            }
            let (start, end) = time::event_bounds(event, cal.timezone.as_deref())?;
            if start < to && end > from {
                found.push(event.clone());
            }
        }
        Ok(found)
    }
    fn todos(&self, calendar: &str) -> Result<Census, CalendarError> {
        self.todo_reads.borrow_mut().push(calendar.to_owned());
        if self.unavailable_todo_list.as_deref() == Some(calendar) {
            return Err(CalendarError::Service("list unavailable".into()));
        }
        self.check()?;
        let mut todos: Vec<_> = self
            .events
            .borrow()
            .iter()
            .filter(|e| e.calendar == calendar && e.component == Component::Todo)
            .cloned()
            .collect();
        todos.sort_by(|a, b| a.uid.cmp(&b.uid));
        let hook = self.after_todo_read.borrow_mut().take();
        if let Some(hook) = hook {
            hook(self);
        }
        Ok(Census {
            todos,
            unreadable: self.unreadable_todos.clone(),
        })
    }
    fn get(&self, calendar: &str, id: &str) -> Result<Event, CalendarError> {
        self.check()?;
        self.events
            .borrow()
            .iter()
            .find(|e| e.calendar == calendar && e.id == id)
            .cloned()
            .ok_or_else(|| CalendarError::NotFound("event".into()))
    }
    fn get_object(&self, calendar: &str, id: &str) -> Result<CalendarObject, CalendarError> {
        self.check()?;
        let events: Vec<_> = self
            .events
            .borrow()
            .iter()
            .filter(|e| e.calendar == calendar && e.id == id)
            .cloned()
            .collect();
        let first = events
            .first()
            .ok_or_else(|| CalendarError::NotFound("event".into()))?;
        Ok(CalendarObject {
            id: id.into(),
            calendar: calendar.into(),
            revision: first.revision.clone(),
            source: first.source.clone(),
            events,
        })
    }
    fn create(&self, event: &Event, confirmed: bool) -> Result<CalendarMutation, CalendarError> {
        self.create_with(event, confirmed)
    }
    fn update(
        &self,
        event: &Event,
        revision: &str,
        confirmed: bool,
    ) -> Result<CalendarMutation, CalendarError> {
        self.update_with(event, revision, confirmed)
    }
    fn delete(
        &self,
        calendar: &str,
        id: &str,
        revision: &str,
        confirmed: bool,
    ) -> Result<CalendarMutation, CalendarError> {
        self.delete_with(calendar, id, revision, confirmed)
    }
    fn free_busy(&self, from: &str, to: &str) -> Result<Vec<BusyInterval>, CalendarError> {
        let mut busy = Vec::new();
        for calendar in self.calendars()? {
            busy.extend(time::busy_events(
                &self.events(&calendar.id, from, to)?,
                calendar.timezone.as_deref(),
                from,
                to,
            )?);
        }
        time::merge_busy(&busy, from, to)
    }
}

impl FakeCalendar {
    fn create_with(
        &self,
        event: &Event,
        confirmed: bool,
    ) -> Result<CalendarMutation, CalendarError> {
        self.check()?;
        crate::source::allowed_with(event, confirmed)?;
        if self
            .events
            .borrow()
            .iter()
            .any(|e| e.calendar == event.calendar && e.uid == event.uid)
        {
            return Err(CalendarError::Conflict("duplicate UID".into()));
        }
        if let Some(result) = self.next_mutation.borrow_mut().take() {
            return result;
        }
        let mut event = event.clone();
        self.revision.set(self.revision.get() + 1);
        event.id = format!("object-{}.ics", self.revision.get());
        event.revision = Some(format!("\"r{}\"", self.revision.get()));
        if event.source.is_none() {
            event.source = Some(crate::source::render_with(&event, None, confirmed)?);
        }
        self.events.borrow_mut().push(event.clone());
        assert!(
            !self.panic_after_write.replace(false),
            "injected crash after remote mutation"
        );
        Ok(CalendarMutation::Applied {
            object_id: event.id.clone(),
            event: Some(event),
        })
    }
    fn update_with(
        &self,
        event: &Event,
        revision: &str,
        confirmed: bool,
    ) -> Result<CalendarMutation, CalendarError> {
        let old = self.get(&event.calendar, &event.id)?;
        crate::source::allowed_with(event, confirmed)?;
        if old.revision.as_deref() != Some(revision) {
            return Err(CalendarError::Conflict("stale revision".into()));
        }
        crate::source::allowed_with(&old, confirmed)?;
        if let Some(result) = self.next_mutation.borrow_mut().take() {
            return result;
        }
        let mut event = event.clone();
        self.revision.set(self.revision.get() + 1);
        event.revision = Some(format!("\"r{}\"", self.revision.get()));
        let mut events = self.events.borrow_mut();
        *events
            .iter_mut()
            .find(|e| e.calendar == event.calendar && e.id == event.id)
            .unwrap() = event.clone();
        assert!(
            !self.panic_after_write.replace(false),
            "injected crash after remote mutation"
        );
        Ok(CalendarMutation::Applied {
            object_id: event.id.clone(),
            event: Some(event),
        })
    }
    fn delete_with(
        &self,
        calendar: &str,
        id: &str,
        revision: &str,
        confirmed: bool,
    ) -> Result<CalendarMutation, CalendarError> {
        if let Some(hook) = self.before_delete.borrow_mut().take() {
            hook(self);
        }
        let old = self.get(calendar, id)?;
        if old.revision.as_deref() != Some(revision) {
            return Err(CalendarError::Conflict("stale revision".into()));
        }
        crate::source::allowed_with(&old, confirmed)?;
        if let Some(result) = self.next_mutation.borrow_mut().take() {
            return result;
        }
        self.events
            .borrow_mut()
            .retain(|e| e.calendar != calendar || e.id != id);
        assert!(
            !self.panic_after_write.replace(false),
            "injected crash after remote mutation"
        );
        Ok(CalendarMutation::Applied {
            object_id: id.into(),
            event: None,
        })
    }
}
