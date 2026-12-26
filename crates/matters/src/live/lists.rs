use stagecoach_types::{
    calendar::{Calendar, CalendarBackend, CalendarError, Census, Component, Event},
    matter::MatterKind,
};
use std::collections::{BTreeMap, BTreeSet};

/// Names in each group are resolved against the same calendar directory as the destinations.
#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct ListGroups {
    pub action_lists: Option<Vec<String>>,
    pub waiting_lists: Option<Vec<String>>,
}

impl ListGroups {
    pub fn resolve(
        &self,
        calendars: &[Calendar],
        action: &str,
        waiting: &str,
    ) -> Result<BTreeMap<String, MatterKind>, String> {
        let mut roles = BTreeMap::new();
        for (destination, names, role) in [
            (action, &self.action_lists, MatterKind::UserAction),
            (waiting, &self.waiting_lists, MatterKind::Waiting),
        ] {
            let default = [destination.to_owned()];
            for name in names.as_deref().unwrap_or(&default) {
                let list = resolve_list(calendars, name)?;
                if roles
                    .insert(list, role)
                    .is_some_and(|previous| previous != role)
                {
                    return Err("configure distinct action and waiting lists".into());
                }
            }
            if roles.get(&resolve_list(calendars, destination)?) != Some(&role) {
                return Err(format!("include {destination:?} in its matter list group"));
            }
        }
        Ok(roles)
    }
}

fn outside_lists<'a>(
    calendars: &'a [Calendar],
    roles: &'a BTreeMap<String, MatterKind>,
) -> impl Iterator<Item = &'a Calendar> {
    calendars
        .iter()
        .filter(|c| c.accepts(Component::Todo) && !roles.contains_key(&c.id))
}

/// A missing UID is only absent when every other to-do calendar can account for it.
pub fn outside_locations(
    backend: &dyn CalendarBackend,
    calendars: &[Calendar],
    roles: &BTreeMap<String, MatterKind>,
) -> (BTreeMap<String, String>, bool) {
    scan_outside(calendars, roles, |lists| backend.todos_batch(lists))
}

pub(super) fn scan_outside(
    calendars: &[Calendar],
    roles: &BTreeMap<String, MatterKind>,
    mut pages: impl FnMut(&[&str]) -> Vec<Result<Census, CalendarError>>,
) -> (BTreeMap<String, String>, bool) {
    let lists: Vec<_> = outside_lists(calendars, roles)
        .map(|list| list.id.as_str())
        .collect();
    let results = pages(&lists);
    if results.len() != lists.len() {
        return (BTreeMap::new(), false);
    }
    let mut found = BTreeMap::new();
    let mut complete = true;
    for (list, page) in lists.iter().zip(results) {
        match page {
            Ok(page) => {
                complete &= page.unreadable.is_empty();
                for todo in page.todos {
                    found.insert(todo.uid, (*list).to_owned());
                }
            }
            Err(_) => complete = false,
        }
    }
    (found, complete)
}

pub fn resolve_list(calendars: &[Calendar], name: &str) -> Result<String, String> {
    if let Some(exact) = calendars.iter().find(|c| c.id == name) {
        return Ok(exact.id.clone());
    }
    let matching: Vec<_> = calendars.iter().filter(|c| c.name == name).collect();
    match matching.as_slice() {
        [only] => Ok(only.id.clone()),
        _ => {
            let why = if matching.is_empty() {
                "names no"
            } else {
                "names more than one"
            };
            Err(format!(
                "the configured name {name:?} {why} calendar; check [calendar]"
            ))
        }
    }
}

/// A census distinguishes a missing UID from an unreadable object or an ambiguous UID.
pub struct ListedTodos {
    pub todos: BTreeMap<String, Event>,
    pub duplicates: BTreeSet<String>,
    pub complete: bool,
}

impl ListedTodos {
    pub fn read(
        backend: &dyn CalendarBackend,
        roles: &BTreeMap<String, MatterKind>,
    ) -> Result<Self, CalendarError> {
        Self::read_with(roles, |lists| backend.todos_batch(lists), |_| {})
    }

    /// Observe physical copies in the same pass that builds the UID and ambiguity indexes.
    pub(super) fn read_with(
        roles: &BTreeMap<String, MatterKind>,
        mut pages: impl FnMut(&[&str]) -> Vec<Result<Census, CalendarError>>,
        mut observe: impl FnMut(&Event),
    ) -> Result<Self, CalendarError> {
        let lists: Vec<_> = roles.keys().map(String::as_str).collect();
        let results = pages(&lists);
        if results.len() != lists.len() {
            return Err(CalendarError::Service(format!(
                "calendar backend returned {} to-do pages for {} lists",
                results.len(),
                lists.len()
            )));
        }
        let mut todos = BTreeMap::new();
        let mut duplicates = BTreeSet::new();
        let mut complete = true;
        for page in results {
            let page = page?;
            complete &= page.unreadable.is_empty();
            for todo in page.todos {
                observe(&todo);
                let uid = todo.uid.clone();
                if todos.insert(uid.clone(), todo).is_some() {
                    duplicates.insert(uid);
                }
            }
        }
        Ok(Self {
            todos,
            duplicates,
            complete,
        })
    }
}

/// New mail-linked VTODO, before the conditional create assigns its resource id.
pub fn mail_todo(
    uid: String,
    calendar: String,
    title: String,
    description: String,
    due: Option<stagecoach_types::calendar::EventTime>,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn todo_calendar(id: &str) -> Calendar {
        Calendar {
            id: id.into(),
            name: id.into(),
            timezone: None,
            components: Some(vec!["VTODO".into()]),
        }
    }

    #[test]
    fn scan_outside_fails_closed_on_mismatched_batch_length() {
        let calendars = vec![todo_calendar("a"), todo_calendar("b")];
        let roles = BTreeMap::new();
        let (found, complete) = scan_outside(&calendars, &roles, |_| vec![Ok(Census::default())]);
        assert!(found.is_empty());
        assert!(!complete);
    }

    #[test]
    fn listed_todos_read_with_errors_on_mismatched_batch_length() {
        let roles = BTreeMap::from([
            ("a".into(), MatterKind::UserAction),
            ("b".into(), MatterKind::Waiting),
        ]);
        let err = ListedTodos::read_with(&roles, |_| vec![Ok(Census::default())], |_| {})
            .err()
            .expect("short batch must fail closed");
        assert!(matches!(err, CalendarError::Service(_)));
    }
}
