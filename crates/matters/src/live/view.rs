//! Read-only projection of persisted matters onto the live calendar census.
use super::{
    lists::scan_outside, CalendarBackend, CalendarError, Event, ListGroups, ListedTodos, Record,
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
        details.next_step = stagecoach_types::matter::reference::body(event.description.as_deref())
            .map(str::to_owned);
        details
    }
}

/// Live pages used to authorize the displayed questions. A page is moved into its view once.
#[derive(Default)]
pub struct CalendarMatters {
    pub records: BTreeMap<(String, String), ProjectedMatter>,
    pub binding_conflicts: BTreeMap<String, String>,
    directory: Option<Vec<super::Calendar>>,
    pages: BTreeMap<String, Result<super::Census, CalendarError>>,
}

impl CalendarMatters {
    pub fn take_directory(
        &mut self,
        backend: &dyn CalendarBackend,
    ) -> Result<Vec<super::Calendar>, CalendarError> {
        self.directory
            .take()
            .map_or_else(|| backend.calendars(), Ok)
    }

    pub fn take_todos(
        &mut self,
        backend: &dyn CalendarBackend,
        list: &str,
    ) -> Result<super::Census, CalendarError> {
        self.pages
            .remove(list)
            .unwrap_or_else(|| backend.todos(list))
    }

    pub fn take_todos_batch(
        &mut self,
        backend: &dyn CalendarBackend,
        lists: &[&str],
    ) -> Vec<Result<super::Census, CalendarError>> {
        let mut results: Vec<Option<Result<super::Census, CalendarError>>> =
            Vec::with_capacity(lists.len());
        let mut missing_indices = Vec::new();
        let mut missing_lists = Vec::new();
        for (idx, &list) in lists.iter().enumerate() {
            if let Some(page) = self.pages.remove(list) {
                results.push(Some(page));
            } else {
                results.push(None);
                missing_indices.push(idx);
                missing_lists.push(list);
            }
        }
        if !missing_lists.is_empty() {
            for (idx, page) in missing_indices
                .into_iter()
                .zip(backend.todos_batch(&missing_lists))
            {
                results[idx] = Some(page);
            }
        }
        results.into_iter().map(Option::unwrap).collect()
    }
}

pub fn calendar_projection(
    backend: &dyn CalendarBackend,
    store: &dyn Store,
    groups: &ListGroups,
    destinations: Option<(&str, &str)>,
) -> Result<CalendarMatters, CalendarError> {
    let mut records = crate::read_records(store).map_err(CalendarError::Other)?;
    let mut snapshot = CalendarMatters::default();
    let mut scope = None;
    if !records.is_empty() {
        if let Some((action, waiting)) = destinations {
            let calendars = backend.calendars()?;
            let roles = groups
                .resolve(&calendars, action, waiting)
                .map_err(CalendarError::Other)?;
            let mut pages = |lists: &[&str]| {
                let results = backend.todos_batch(lists);
                for (list, result) in lists.iter().zip(&results) {
                    snapshot.pages.insert((*list).to_owned(), result.clone());
                }
                results
            };
            let live = ListedTodos::read_with(&roles, &mut pages, |_| {})?;
            let missing = records
                .iter()
                .any(|r| !live.todos.contains_key(r.todo_uid()));
            let (outside, readable) = if missing {
                scan_outside(&calendars, &roles, pages)
            } else {
                (BTreeMap::new(), true)
            };
            let bindings = super::binding::resolve(&records, &live, &outside, readable);
            records.retain_mut(|r| {
                let Ok(bound) = &bindings[&r.matter.uid] else {
                    if let Err(reason) = &bindings[&r.matter.uid] {
                        snapshot
                            .binding_conflicts
                            .insert(r.matter.uid.clone(), reason.clone());
                    }
                    return false;
                };
                match live.todos.get(bound) {
                    Some(todo) if !live.duplicates.contains(bound) => {
                        if !r.same_step(todo, roles[&todo.calendar]) || r.asks_about_deletion() {
                            r.question = None;
                        }
                        r.calendar = todo.calendar.clone();
                        r.cache.todo = Some(todo.clone());
                        true
                    }
                    None if outside.contains_key(r.todo_uid()) => {
                        r.calendar = outside[r.todo_uid()].clone();
                        r.question = None;
                        true
                    }
                    None => live.complete && readable && roles.contains_key(&r.calendar),
                    _ => false,
                }
            });
            snapshot.directory = Some(calendars);
            scope = Some(roles);
        }
    }
    for record in records {
        let is_frozen = scope
            .as_ref()
            .is_some_and(|roles| !roles.contains_key(&record.calendar));
        snapshot.records.insert(
            (record.calendar.clone(), record.todo_uid().to_owned()),
            ProjectedMatter {
                record,
                frozen: is_frozen,
            },
        );
    }
    Ok(snapshot)
}
