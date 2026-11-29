//! Read-only projection of persisted matters onto the live calendar census.
use super::{
    outside_locations, CalendarBackend, CalendarError, Event, ListGroups, ListedTodos, Record,
    Store,
};
use std::collections::BTreeMap;

pub struct ProjectedMatter {
    pub record: Record,
    pub frozen: bool,
}

impl ProjectedMatter {
    pub fn live_details(&self, event: &Event) -> stagecoach_types::matter::Details {
        let mut details = self.record.details();
        details.next_step = event.description.clone();
        details
    }
}

pub type CalendarMatters = BTreeMap<(String, String), ProjectedMatter>;

pub fn calendar_projection(
    backend: &dyn CalendarBackend,
    store: &dyn Store,
    groups: &ListGroups,
    destinations: Option<(&str, &str)>,
) -> Result<CalendarMatters, CalendarError> {
    let mut records = crate::read_records(store).map_err(CalendarError::Other)?;
    let mut scope = None;
    if !records.is_empty() {
        if let Some((action, waiting)) = destinations {
            let calendars = backend.calendars()?;
            let roles = groups
                .resolve(&calendars, action, waiting)
                .map_err(CalendarError::Other)?;
            let live = ListedTodos::read(backend, &roles)?;
            let missing = records
                .iter()
                .any(|r| !live.todos.contains_key(r.todo_uid()));
            let (outside, readable) = if missing {
                outside_locations(backend, &calendars, &roles)
            } else {
                Default::default()
            };
            records.retain_mut(|r| match live.todos.get(r.todo_uid()) {
                Some(todo) if !live.duplicates.contains(r.todo_uid()) => {
                    if !r.same_step(todo, roles[&todo.calendar]) || r.asks_about_deletion() {
                        r.question = None;
                    }
                    r.calendar = todo.calendar.clone();
                    true
                }
                None if outside.contains_key(r.todo_uid()) => {
                    r.calendar = outside[r.todo_uid()].clone();
                    r.question = None;
                    true
                }
                None => live.complete && readable && roles.contains_key(&r.calendar),
                _ => false,
            });
            scope = Some(roles);
        }
    }
    let mut joined = BTreeMap::new();
    for record in records {
        let is_frozen = scope
            .as_ref()
            .is_some_and(|roles| !roles.contains_key(&record.calendar));
        joined.insert(
            (record.calendar.clone(), record.todo_uid().to_owned()),
            ProjectedMatter {
                record,
                frozen: is_frozen,
            },
        );
    }
    Ok(joined)
}
