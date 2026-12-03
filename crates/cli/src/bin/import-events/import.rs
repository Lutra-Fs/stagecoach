//! Bind legacy events to a snapshot of existing to-dos without calendar mutations.
mod bindings;
mod source;
use bindings::Bindings;
use serde::Serialize;
use stagecoach_matters::live::{outside_locations, ListGroups, ListedTodos};
use stagecoach_store::SqliteStore;
use stagecoach_types::{calendar::CalendarBackend, matter::*, Store};
use std::path::Path;

#[derive(Default, Serialize)]
pub struct Report {
    pub records: Vec<Record<Question>>,
    pub notices: Vec<Notice>,
}

#[derive(Serialize)]
pub struct Notice {
    pub event_id: String,
    pub title: String,
    pub reason: String,
}

pub struct EventStore(Vec<source::LegacyEvent>);

impl EventStore {
    pub fn read(path: &Path) -> Result<Self, String> {
        source::read(path)
            .map(Self)
            .map_err(|e| format!("read event store {}: {e}", path.display()))
    }
    pub fn import(
        self,
        calendar: &dyn CalendarBackend,
        store: &SqliteStore,
        action: &str,
        waiting: &str,
        groups: &ListGroups,
        dry: bool,
    ) -> Result<Report, String> {
        let _lock = store.lock().map_err(|e| e.to_string())?;
        let lists = calendar.calendars().map_err(|e| e.to_string())?;
        let roles = groups.resolve(&lists, action, waiting)?;
        let calendars = roles.keys().cloned().collect();
        let census = ListedTodos::read(calendar, &roles).map_err(|e| e.to_string())?;
        let mut bindings = Bindings::new(store.matters().map_err(|e| e.to_string())?);
        let mut outside = None;
        let mut report = Report::default();
        for event in self.0 {
            let event_id = event.id.clone();
            let title = event.title.clone();
            let mut notice = |reason: String| {
                report.notices.push(Notice {
                    event_id: event_id.clone(),
                    title: title.clone(),
                    reason,
                })
            };
            let Some(uid) = event.uid.clone() else {
                notice("no linked reminder".into());
                continue;
            };
            if census.duplicates.contains(&uid) {
                notice(format!(
                    "multiple to-dos with UID {uid} in the configured lists"
                ));
                continue;
            }
            let Some(todo) = census.todos.get(&uid) else {
                let (locations, complete) =
                    outside.get_or_insert_with(|| outside_locations(calendar, &lists, &roles));
                notice(if let Some(list) = locations.get(&uid) {
                    format!("UID {uid} is outside the configured lists ({list})")
                } else if census.complete && *complete {
                    format!("missing to-do with UID {uid}")
                } else {
                    format!("UID {uid} unresolved in an incomplete census")
                });
                continue;
            };
            if store.imported_event(&event.id).map_err(|e| e.to_string())? {
                notice(format!("event already imported ({uid})"));
                continue;
            }
            let mut record = match bindings.record(todo, roles[&todo.calendar]) {
                Ok(record) => record,
                Err(reason) => {
                    notice(reason);
                    continue;
                }
            };
            bindings.merge(&mut record, event, notice);
            if !dry {
                store
                    .save_imported_matter(&event_id, &record, &calendars)
                    .map_err(|e| format!("save event {event_id} ({uid}): {e}; rerun to resume"))?;
            }
            report.records.push(record.map_question(|q| q.prompt));
        }
        Ok(report)
    }
}
