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
            let fetched = backend.todos_batch(&missing_lists);
            if fetched.len() == missing_lists.len() {
                for (idx, page) in missing_indices.into_iter().zip(fetched) {
                    results[idx] = Some(page);
                }
            } else {
                let error = CalendarError::Service(format!(
                    "calendar backend returned {} to-do pages for {} lists",
                    fetched.len(),
                    missing_lists.len()
                ));
                for idx in missing_indices {
                    results[idx] = Some(Err(error.clone()));
                }
            }
        }
        results
            .into_iter()
            .map(|slot| {
                slot.unwrap_or_else(|| {
                    Err(CalendarError::Service(
                        "missing to-do page in batch response".into(),
                    ))
                })
            })
            .collect()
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
                if results.len() == lists.len() {
                    for (list, result) in lists.iter().zip(&results) {
                        snapshot.pages.insert((*list).to_owned(), result.clone());
                    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use stagecoach_types::calendar::{BusyInterval, Calendar, CalendarMutation, CalendarObject};

    struct ShortBatchBackend;

    impl CalendarBackend for ShortBatchBackend {
        fn calendars(&self) -> Result<Vec<Calendar>, CalendarError> {
            Ok(vec![])
        }
        fn event_uids(&self, _: &str) -> Result<std::collections::HashSet<String>, CalendarError> {
            Ok(Default::default())
        }
        fn has_event_uid(&self, _: &str, _: &str) -> Result<bool, CalendarError> {
            Ok(false)
        }
        fn events(&self, _: &str, _: &str, _: &str) -> Result<Vec<Event>, CalendarError> {
            Ok(vec![])
        }
        fn todos(&self, _: &str) -> Result<super::super::Census, CalendarError> {
            Ok(Default::default())
        }
        fn todos_batch(&self, _: &[&str]) -> Vec<Result<super::super::Census, CalendarError>> {
            vec![]
        }
        fn get(&self, _: &str, _: &str) -> Result<Event, CalendarError> {
            Err(CalendarError::NotFound("unused".into()))
        }
        fn get_object(&self, _: &str, _: &str) -> Result<CalendarObject, CalendarError> {
            Err(CalendarError::NotFound("unused".into()))
        }
        fn create(&self, _: &Event, _: bool) -> Result<CalendarMutation, CalendarError> {
            Err(CalendarError::Service("unused".into()))
        }
        fn update(&self, _: &Event, _: &str, _: bool) -> Result<CalendarMutation, CalendarError> {
            Err(CalendarError::Service("unused".into()))
        }
        fn delete(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: bool,
        ) -> Result<CalendarMutation, CalendarError> {
            Err(CalendarError::Service("unused".into()))
        }
        fn free_busy(&self, _: &str, _: &str) -> Result<Vec<BusyInterval>, CalendarError> {
            Ok(vec![])
        }
    }

    #[test]
    fn take_todos_batch_returns_service_error_on_short_backend_batch() {
        let mut matters = CalendarMatters::default();
        let results = matters.take_todos_batch(&ShortBatchBackend, &["a", "b"]);
        assert_eq!(results.len(), 2);
        assert!(matches!(results[0], Err(CalendarError::Service(_))));
        assert!(matches!(results[1], Err(CalendarError::Service(_))));
    }
}
