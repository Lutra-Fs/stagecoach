use super::{outside_locations, History, ListGroups, ListedTodos};
use stagecoach_types::{
    calendar::{CalendarBackend, Event},
    Store,
};

/// Locate the sole open to-do bound to this matter, using the current lists and durable history.
pub fn completion_target(
    uid: &str,
    backend: &dyn CalendarBackend,
    store: &dyn Store,
    groups: &ListGroups,
    action: Option<&str>,
    waiting: Option<&str>,
) -> Result<Event, String> {
    let guard = stagecoach_types::OpLockGuard::acquire(store).map_err(|e| e.to_string())?;
    let records = store.matters().map_err(|e| e.to_string())?;
    let record = records.iter().find(|r| r.matter.uid == uid);
    let bound = record.map_or(uid, |r| r.todo_uid());
    if records
        .iter()
        .any(|r| r.matter.uid != uid && r.todo_uid() == bound)
    {
        return Err("to-do belongs to another matter; check the UID in matters --json".into());
    }
    let calendars = backend.calendars().map_err(|e| e.to_string())?;
    let roles = groups.resolve(
        &calendars,
        action.ok_or("configure calendar.todo_list")?,
        waiting.ok_or("configure calendar.waiting_list")?,
    )?;
    let open = |todo: &Event| {
        !todo.status.as_deref().is_some_and(|s| {
            s.eq_ignore_ascii_case("COMPLETED") || s.eq_ignore_ascii_case("CANCELLED")
        })
    };
    let mut open_copies = Vec::new();
    let read = ListedTodos::read_with(backend, &roles, |event| {
        if open_copies.len() < 2 && event.uid == bound && open(event) {
            open_copies.push(event.clone());
        }
    })
    .map_err(|e| e.to_string())?;
    if !read.complete {
        return Err("could not read every configured to-do; refresh the lists".into());
    }
    let history = History::read(&guard, &read, &roles, true).map_err(|e| e.to_string())?;
    if history.copies.get(uid).is_some_and(|copies| {
        copies.iter().any(|copy| {
            copy != bound
                && (read.duplicates.contains(copy) || read.todos.get(copy).is_none_or(open))
        })
    }) || history
        .copies
        .iter()
        .any(|(owner, copies)| owner != uid && copies.contains(bound))
    {
        return Err("ambiguous matter UID; inspect the to-do copies before completing".into());
    }
    if open_copies.len() > 1 {
        return Err("ambiguous matter UID; more than one open to-do".into());
    }
    let todo = open_copies.pop();
    if todo.is_none() || record.is_some_and(|r| !roles.contains_key(&r.calendar)) {
        let (outside, complete) = outside_locations(backend, &calendars, &roles);
        if outside.contains_key(bound) {
            return Err("to-do is frozen outside the configured lists".into());
        }
        if !complete {
            return Err("could not locate the to-do; refresh the calendars".into());
        }
    }
    todo.ok_or_else(|| "no open to-do for this UID".into())
}
