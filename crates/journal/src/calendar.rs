//! Durable write-ahead calendar changes; interrupted calls are never replayed.
use stagecoach_caldav::{allow_delete, source, time, validate_revision, writable_event};
use stagecoach_types::{calendar::*, OpLockGuard, Store};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum Write {
    Create(Event),
    /// A VTODO copied between lists or restored from the last phone census.
    CopyTodo(Event),
    Update {
        event: Event,
        revision: String,
    },
    Delete {
        calendar: String,
        id: String,
        revision: String,
    },
    Undo(i64),
}
fn snapshot(mut event: Event, confirmed: bool) -> Result<CalendarSnapshot, CalendarError> {
    source::allowed_with(&event, confirmed)?;
    let raw = event
        .source
        .take()
        .ok_or_else(|| time::invalid("private undo source missing"))?;
    source::validate_with(&raw, &event, confirmed)?;
    Ok(CalendarSnapshot { event, source: raw })
}
fn current(
    backend: &dyn CalendarBackend,
    calendar: &str,
    id: &str,
    revision: &str,
    confirmed: bool,
) -> Result<CalendarSnapshot, CalendarError> {
    validate_revision(revision)?;
    let object = backend.get_object(calendar, id)?;
    if object
        .revision
        .as_deref()
        .map(stagecoach_caldav::dav::normalize_etag)
        != Some(stagecoach_caldav::dav::normalize_etag(revision))
    {
        return Err(CalendarError::Conflict(
            "event changed; refresh it before writing".into(),
        ));
    }
    snapshot(writable_event(object, confirmed)?, confirmed)
}
/// Check a prospective operation without an intent or remote mutation. Used for confirmation previews.
/// Returned snapshots are private; callers must expose only their Event projections.
pub fn preview_locked(
    backend: &dyn CalendarBackend,
    store: &OpLockGuard<'_>,
    write: Write,
) -> Result<CalendarChange, CalendarError> {
    prepare(backend, &**store, write, true).map(|(_, change)| change)
}
pub fn execute(
    backend: &dyn CalendarBackend,
    store: &dyn Store,
    write: Write,
) -> Result<CalendarChange, CalendarError> {
    execute_in_set(backend, store, write, None)
}
// Follow only durable reversals of dependent operations in the same original set.
// Never adopt the current backend ETag: an unrelated edit must still conflict.
fn restored_target(
    store: &dyn Store,
    original: &CalendarChange,
) -> Result<Option<(String, String)>, CalendarError> {
    let (
        Some(set),
        Some(expected),
        Some(CalendarMutation::Applied {
            event: Some(event), ..
        }),
    ) = (&original.set_id, &original.proposed, &original.mutation)
    else {
        return Ok(None);
    };
    let Some(mut revision) = event.revision.clone() else {
        return Ok(None);
    };
    let mut id = event.id.clone();
    let changes = store.calendar_changes_in_set_after(set, original.id)?;
    for later in changes.iter().filter(|c| c.reverses.is_none()) {
        let Some(before) = &later.before else {
            continue;
        };
        if before.event.calendar != event.calendar
            || before.event.id != id
            || before
                .event
                .revision
                .as_deref()
                .map(stagecoach_caldav::dav::normalize_etag)
                != Some(stagecoach_caldav::dav::normalize_etag(&revision))
            || !source::equivalent(&before.source, &expected.source)
        {
            continue;
        }
        let Some(rid) = later.undone_by else {
            continue;
        };
        let Some(reverse) = store.calendar_change(rid)? else {
            continue;
        };
        if reverse.rejected || reverse.reverses != Some(later.id) {
            continue;
        }
        let (
            Some(restored),
            Some(CalendarMutation::Applied {
                event: Some(result),
                ..
            }),
        ) = (&reverse.proposed, &reverse.mutation)
        else {
            continue;
        };
        if result.uid != event.uid
            || result.calendar != event.calendar
            || !source::equivalent(&restored.source, &expected.source)
        {
            continue;
        }
        if let Some(next) = &result.revision {
            id = result.id.clone();
            revision = next.clone();
        }
    }
    Ok(Some((id, revision)))
}
/// Matters follow the proposed UID even when the destination list changes.
pub fn check_pending_create(changes: &[CalendarChange], uid: &str) -> Result<(), CalendarError> {
    if let Some(pending) = changes.iter().find(|c| {
        c.operation == "create"
            && !c.rejected
            && !matches!(c.mutation, Some(CalendarMutation::Applied { .. }))
            && c.proposed.as_ref().is_some_and(|s| s.event.uid == uid)
    }) {
        return Err(pending.unverified_error());
    }
    Ok(())
}

fn is_matter_todo(event: &Event) -> bool {
    event.component == Component::Todo
        && ["stagecoach-matter-", "stagecoach-step-", "stagecoach-mail-"]
            .iter()
            .any(|prefix| event.uid.starts_with(prefix))
}

/// What a write targets on its calendar: a create names the UID its object will carry; an
/// update names an existing object by the UID and server id its caller holds; a delete
/// names one by server id alone.
#[derive(Clone, Copy)]
enum Target<'a> {
    Uid(&'a str),
    Object { uid: Option<&'a str>, id: &'a str },
}

/// Whether one unapplied change concerns the object a write targets. Blocking is scoped to
/// the object: an interrupted write to one event never freezes a calendar for every other
/// event. The change concerns the target when a snapshot carries the target's UID (or, for
/// an existing object, its server id), or when its uncertain create receipt already knows the
/// object's id. A change whose snapshots carry no UID could be anything, so it blocks every
/// write to its calendar.
fn concerns(change: &CalendarChange, target: Target<'_>) -> bool {
    let snapshots: Vec<_> = change.before.iter().chain(&change.proposed).collect();
    if snapshots.is_empty() || snapshots.iter().any(|s| s.event.uid.is_empty()) {
        return true;
    }
    match target {
        Target::Uid(uid) => snapshots.iter().any(|s| s.event.uid == uid),
        Target::Object { uid, id } => {
            snapshots
                .iter()
                .any(|s| uid.is_some_and(|uid| s.event.uid == uid) || s.event.id == id)
                || matches!(
                    &change.mutation,
                    Some(CalendarMutation::Queued { object_id })
                        | Some(CalendarMutation::Unconfirmed {
                            object_id: Some(object_id),
                        }) if object_id == id
                )
        }
    }
}

fn prepare(
    backend: &dyn CalendarBackend,
    store: &dyn Store,
    mut write: Write,
    confirmed: bool,
) -> Result<(Write, CalendarChange), CalendarError> {
    let copying = matches!(write, Write::CopyTodo(_));
    if let Write::CopyTodo(e) = write {
        if e.component != Component::Todo || e.source.is_none() {
            return Err(time::invalid("a to-do copy requires its calendar source"));
        }
        write = Write::Create(e);
    }
    let mut reverses = None;
    let mut restoring = false;
    if let Write::Undo(id) = write {
        let original = store
            .calendar_change(id)?
            .ok_or_else(|| time::invalid("unknown calendar change"))?;
        if original.undone_by.is_some()
            || !matches!(original.mutation, Some(CalendarMutation::Applied { .. }))
        {
            return Err(time::invalid(
                "change is not confirmed or was already undone",
            ));
        }
        let restored_target = restored_target(store, &original)?;
        write = match original
            .undo
            .ok_or_else(|| time::invalid("change has no safe undo"))?
        {
            CalendarUndo::Matter { .. } => {
                return Err(time::invalid("undo the change set to correct this matter"))
            }
            CalendarUndo::Created {
                calendar,
                id,
                revision,
            } => {
                let (id, revision) = restored_target.clone().unwrap_or((id, revision));
                let proposed = original
                    .proposed
                    .ok_or_else(|| time::invalid("missing created object"))?;
                if proposed.event.component == Component::Todo {
                    let mut event = proposed.event;
                    event.id = id;
                    event.status = Some("CANCELLED".into());
                    event.completed = None;
                    event.source = Some(source::render(&event, Some(&proposed.source))?);
                    Write::Update { event, revision }
                } else {
                    Write::Delete {
                        calendar,
                        id,
                        revision,
                    }
                }
            }
            CalendarUndo::Updated { original, revision } => {
                let mut event = original.event;
                event.source = Some(original.source);
                let (id, revision) = restored_target
                    .clone()
                    .unwrap_or((event.id.clone(), revision));
                event.id = id;
                Write::Update { event, revision }
            }
            CalendarUndo::Deleted { original } => {
                let mut event = original.event;
                event.source = Some(original.source);
                event.id.clear();
                event.revision = None;
                restoring = true;
                Write::Create(event)
            }
        };
        reverses = Some(id);
    }
    let calendar = match &write {
        Write::Create(e) | Write::Update { event: e, .. } => &e.calendar,
        Write::Delete { calendar, .. } => calendar,
        Write::CopyTodo(_) | Write::Undo(_) => unreachable!(),
    }
    .clone();
    let changes = store.pending_calendar_changes()?;
    // The first unapplied change on this calendar that concerns what the write targets.
    let blocking = |target: Target<'_>| {
        changes.iter().find(|c| {
            c.calendar == calendar
                && !c.rejected
                && !matches!(c.mutation, Some(CalendarMutation::Applied { .. }))
                && concerns(c, target)
        })
    };
    let (operation, before, proposed) = match &mut write {
        Write::Create(event) => {
            if is_matter_todo(event) {
                check_pending_create(&changes, &event.uid)?;
            }
            if let Some(pending) = blocking(Target::Uid(&event.uid)) {
                return Err(pending.unverified_error());
            }
            source::normalize(event);
            source::precision(event)?;
            source::allowed_with(event, confirmed)?;
            if !restoring && !copying {
                event.source = Some(source::render_with(event, None, confirmed)?);
            }
            (
                if restoring {
                    "restore_delete"
                } else {
                    "create"
                },
                None,
                Some(snapshot(event.clone(), confirmed)?),
            )
        }
        Write::Update { event, revision } => {
            source::normalize(event);
            source::precision(event)?;
            // Checked before the backend is asked: a replay of an interrupted update names
            // the object whose outcome is uncertain, which the receipt says more precisely
            // than the stale revision it also carries.
            if let Some(pending) = blocking(Target::Object {
                uid: Some(&event.uid),
                id: &event.id,
            }) {
                return Err(pending.unverified_error());
            }
            let old = current(backend, &event.calendar, &event.id, revision, confirmed)?;
            source::allowed_with(event, confirmed)?;
            if event.uid != old.event.uid {
                return Err(time::invalid("updates cannot change UID"));
            }
            if reverses.is_none() {
                event.source = Some(source::render_with(event, Some(&old.source), confirmed)?);
            }
            (
                "update",
                Some(old),
                Some(snapshot(event.clone(), confirmed)?),
            )
        }
        Write::Delete {
            calendar: target,
            id,
            revision,
        } => {
            if let Some(pending) = blocking(Target::Object { uid: None, id }) {
                return Err(pending.unverified_error());
            }
            let old = current(backend, target, id, revision, confirmed)?;
            allow_delete(&old.event)?;
            ("delete", Some(old), None)
        }
        Write::CopyTodo(_) | Write::Undo(_) => unreachable!(),
    };
    let change = CalendarChange {
        matter_edit: false,
        matter_origin: None,
        transfer_matter: None,
        restore_origin: None,
        at: None,
        set_id: None,
        id: 0,
        calendar,
        operation: operation.into(),
        before,
        proposed,
        mutation: None,
        undo: None,
        reverses,
        undone_by: None,
        rejected: false,
    };
    Ok((write, change))
}
/// Execute a direct calendar write. Attendee proposals require a claimed confirmation.
pub fn execute_in_set(
    backend: &dyn CalendarBackend,
    store: &dyn Store,
    write: Write,
    set_id: Option<&str>,
) -> Result<CalendarChange, CalendarError> {
    let guard = OpLockGuard::acquire(store)?;
    execute_locked(backend, &guard, write, WriteIntent::Direct { set_id })
}

/// Information persisted alongside a calendar intent. Matter steps always use unconfirmed writes.
pub enum WriteIntent<'a> {
    Direct {
        set_id: Option<&'a str>,
    },
    Confirmed {
        set_id: &'a str,
    },
    Matter {
        set_id: &'a str,
        transfer: Option<&'a str>,
        origin: Option<MatterOrigin>,
    },
}

/// Apply a change under the caller's existing operation lock.
///
/// ```compile_fail
/// use stagecoach_journal::calendar::{execute_locked, Write, WriteIntent};
/// use stagecoach_types::{calendar::CalendarBackend, Store};
/// fn submit(backend: &dyn CalendarBackend, store: &dyn Store, write: Write) {
///     execute_locked(backend, store, write, WriteIntent::Direct { set_id: None }).unwrap();
/// }
/// ```
pub fn execute_locked(
    backend: &dyn CalendarBackend,
    store: &OpLockGuard<'_>,
    write: Write,
    intent: WriteIntent<'_>,
) -> Result<CalendarChange, CalendarError> {
    let (set_id, confirmed) = match &intent {
        WriteIntent::Direct { set_id } => (*set_id, false),
        WriteIntent::Confirmed { set_id } => (Some(*set_id), true),
        WriteIntent::Matter { set_id, .. } => (Some(*set_id), false),
    };
    let (write, mut change) = prepare(backend, &**store, write, confirmed)?;
    change.set_id = set_id.map(str::to_owned);
    if let WriteIntent::Matter {
        transfer, origin, ..
    } = intent
    {
        change.matter_edit = true;
        change.matter_origin = origin;
        change.transfer_matter = transfer.map(str::to_owned);
    }
    change.id = store.begin_calendar(&change)?;
    let result = match write {
        Write::Create(event) => backend.create(&event, confirmed),
        Write::Update { event, revision } => backend.update(&event, &revision, confirmed),
        Write::Delete {
            calendar,
            id,
            revision,
        } => backend.delete(&calendar, &id, &revision, confirmed),
        Write::CopyTodo(_) | Write::Undo(_) => unreachable!(),
    };
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            change.rejected = true;
            store.finish_calendar(&change)?;
            return Err(error);
        }
    };
    attach_undo(&mut change, &result);
    change.mutation = Some(result);
    store.finish_calendar(&change)?;
    Ok(change)
}

fn attach_undo(change: &mut CalendarChange, result: &CalendarMutation) {
    if change.involves_attendees() {
        // Confirmed attendee writes remain irreversible even when a later census verifies them.
        change.undo = None;
        return;
    }
    if let CalendarMutation::Applied { object_id, event } = result {
        change.undo = match (change.before.clone(), event) {
            (None, Some(event)) => event
                .revision
                .clone()
                .map(|revision| CalendarUndo::Created {
                    calendar: change.calendar.clone(),
                    id: object_id.clone(),
                    revision,
                }),
            (Some(original), Some(event)) => event
                .revision
                .clone()
                .map(|revision| CalendarUndo::Updated { original, revision }),
            (Some(original), None) => Some(CalendarUndo::Deleted { original }),
            _ => None,
        };
    }
}

/// Resolve a previously journalled matter step from the exact proposed calendar source.
pub fn reconcile_proposal(
    change: &mut CalendarChange,
    event: &Event,
    complete_census: bool,
) -> bool {
    if change.rejected || matches!(change.mutation, Some(CalendarMutation::Applied { .. })) {
        return false;
    }
    let original_id = change.before.as_ref().map(|s| s.event.id.as_str());
    let receipt_id = match &change.mutation {
        Some(CalendarMutation::Queued { object_id })
        | Some(CalendarMutation::Unconfirmed {
            object_id: Some(object_id),
        }) => Some(object_id.as_str()),
        _ => None,
    };
    // An update stays on its original resource. A create without a server ID relies
    // on census uniqueness, which an unreadable object could otherwise invalidate.
    if original_id.is_some_and(|id| event.id != id)
        || receipt_id.is_some_and(|id| event.id != id)
        || (original_id.is_none() && receipt_id.is_none() && !complete_census)
    {
        return false;
    }
    let result = match &change.proposed {
        Some(proposed)
            if event.calendar == change.calendar
                && event
                    .revision
                    .as_deref()
                    .is_some_and(|r| validate_revision(r).is_ok())
                && event.uid == proposed.event.uid
                && event
                    .source
                    .as_deref()
                    .is_some_and(|raw| source::equivalent(raw, &proposed.source)) =>
        {
            CalendarMutation::Applied {
                object_id: event.id.clone(),
                event: Some(event.clone()),
            }
        }
        _ => return false,
    };
    attach_undo(change, &result);
    change.mutation = Some(result);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use stagecoach_caldav::testing::FakeCalendar;
    use stagecoach_store::SqliteStore;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    pub(super) fn event() -> Event {
        Event {
            id: String::new(),
            uid: "durable-test".into(),
            calendar: "test".into(),
            title: "Original".into(),
            start: Some(EventTime::DateTime("2026-11-15T01:00:00Z".into())),
            end: Some(EventTime::DateTime("2026-11-15T02:00:00Z".into())),
            location: None,
            description: None,
            attendees: vec![],
            recurrence: None,
            revision: None,
            source: None,
            busy: true,
            recurrence_id: None,
            recurring: false,
            timezone: Some("UTC".into()),
            organizer: None,
            sequence: 0,
            status: None,
            transparency: None,
            due: None,
            completed: None,
            priority: None,
            component: Component::Event,
        }
    }
    pub(super) fn backend() -> FakeCalendar {
        FakeCalendar::new(
            vec![Calendar {
                id: "test".into(),
                name: "Test".into(),
                timezone: Some("UTC".into()),
                components: None,
            }],
            vec![],
        )
    }
    pub(super) fn applied(change: &CalendarChange) -> Event {
        match &change.mutation {
            Some(CalendarMutation::Applied { event: Some(e), .. }) => e.clone(),
            _ => panic!("expected applied event"),
        }
    }
    #[test]
    fn durable_create_update_delete_and_all_undos_preserve_source() {
        for operation in 0..3 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("db");
            let store = SqliteStore::open(&path).unwrap();
            let backend = backend();
            let created = execute(&backend, &store, Write::Create(event())).unwrap();
            let original = applied(&created);
            let change = match operation {
                0 => created,
                1 => {
                    let mut proposed = original.clone();
                    proposed.title = "Changed".into();
                    execute(
                        &backend,
                        &store,
                        Write::Update {
                            event: proposed,
                            revision: original.revision.clone().unwrap(),
                        },
                    )
                    .unwrap()
                }
                _ => execute(
                    &backend,
                    &store,
                    Write::Delete {
                        calendar: original.calendar.clone(),
                        id: original.id.clone(),
                        revision: original.revision.clone().unwrap(),
                    },
                )
                .unwrap(),
            };
            let saved_source = change.before.as_ref().map(|b| b.source.clone());
            drop(store);
            let store = SqliteStore::open(&path).unwrap();
            let undone = execute(&backend, &store, Write::Undo(change.id)).unwrap();
            assert_eq!(
                store.calendar_change(change.id).unwrap().unwrap().undone_by,
                Some(undone.id)
            );
            assert!(execute(&backend, &store, Write::Undo(change.id)).is_err());
            if operation == 0 {
                assert!(backend.events.borrow().is_empty());
            } else {
                let restored = applied(&undone);
                assert_eq!(restored.source, saved_source);
                assert_eq!(restored.uid, original.uid);
                if operation == 2 {
                    assert_ne!(restored.id, original.id);
                    assert_eq!(undone.operation, "restore_delete");
                }
            }
        }
    }
    #[test]
    fn conflicts_on_each_write_and_undo_are_recorded_without_replay() {
        for undo in [false, true] {
            for operation in 0..3 {
                let store = stagecoach_store::SqliteStore::in_memory().unwrap();
                let backend = backend();
                let created = execute(&backend, &store, Write::Create(event())).unwrap();
                let original = applied(&created);
                let make = || match operation {
                    0 => {
                        let mut e = event();
                        e.uid = "another".into();
                        Write::Create(e)
                    }
                    1 => {
                        let mut e = original.clone();
                        e.title = "Changed".into();
                        Write::Update {
                            event: e,
                            revision: original.revision.clone().unwrap(),
                        }
                    }
                    _ => Write::Delete {
                        calendar: original.calendar.clone(),
                        id: original.id.clone(),
                        revision: original.revision.clone().unwrap(),
                    },
                };
                let write = if undo {
                    let c = execute(&backend, &store, make()).unwrap();
                    Write::Undo(c.id)
                } else {
                    make()
                };
                *backend.next_mutation.borrow_mut() =
                    Some(Err(CalendarError::Conflict("fixture conflict".into())));
                assert!(matches!(
                    execute(&backend, &store, write),
                    Err(CalendarError::Conflict(_))
                ));
                let changes = store.calendar_changes().unwrap();
                assert!(changes.last().unwrap().rejected);
                assert!(changes.last().unwrap().undo.is_none());
                assert!(changes.iter().all(|c| c.undone_by.is_none()));
            }
        }
    }
    #[test]
    fn queued_and_unconfirmed_results_survive_reopen_and_disable_undo_and_replay() {
        for mutation in [
            CalendarMutation::Queued {
                object_id: "queued".into(),
            },
            CalendarMutation::Unconfirmed { object_id: None },
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("db");
            let store = SqliteStore::open(&path).unwrap();
            let backend = backend();
            *backend.next_mutation.borrow_mut() = Some(Ok(mutation.clone()));
            let change = execute(&backend, &store, Write::Create(event())).unwrap();
            assert!(change.undo.is_none());
            drop(store);
            let store = SqliteStore::open(&path).unwrap();
            assert_eq!(
                store.calendar_change(change.id).unwrap().unwrap().mutation,
                Some(mutation)
            );
            assert!(execute(&backend, &store, Write::Undo(change.id)).is_err());
            assert!(execute(&backend, &store, Write::Create(event())).is_err());
            assert_eq!(store.calendar_changes().unwrap().len(), 1);
        }
    }
    #[test]
    fn crashes_after_each_remote_write_leave_private_intents_and_no_replay() {
        for undo in [false, true] {
            for operation in 0..3 {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("db");
                let store = SqliteStore::open(&path).unwrap();
                let backend = backend();
                let created = execute(&backend, &store, Write::Create(event())).unwrap();
                let e = applied(&created);
                let mut second = event();
                second.uid = "second".into();
                let write = match operation {
                    0 => Write::Create(second.clone()),
                    1 => Write::Update {
                        event: e.clone(),
                        revision: e.revision.clone().unwrap(),
                    },
                    _ => Write::Delete {
                        calendar: e.calendar.clone(),
                        id: e.id.clone(),
                        revision: e.revision.clone().unwrap(),
                    },
                };
                let (write, replay) = if undo {
                    let c = execute(&backend, &store, write.clone()).unwrap();
                    (Write::Undo(c.id), Write::Undo(c.id))
                } else {
                    (write.clone(), write)
                };
                backend.panic_after_write.set(true);
                assert!(
                    catch_unwind(AssertUnwindSafe(|| execute(&backend, &store, write))).is_err()
                );
                drop(store);
                let store = SqliteStore::open(&path).unwrap();
                let changes = store.calendar_changes().unwrap();
                let pending = changes.last().unwrap();
                assert!(pending.mutation.is_none());
                assert!(pending.undo.is_none());
                assert!(pending.before.is_some() || pending.proposed.is_some());
                assert_eq!(
                    snapshots_uid(pending),
                    if operation == 0 {
                        "second"
                    } else {
                        "durable-test"
                    },
                    "the pending row names the object it touched"
                );
                // The same write again is the replay the receipt must block, naming that
                // receipt; an independent object on the same calendar is not held hostage.
                assert!(
                    matches!(
                        execute(&backend, &store, replay),
                        Err(CalendarError::Unverified { receipt_id, .. }) if receipt_id == pending.id
                    ),
                    "{operation}/{undo}"
                );
                let mut independent = event();
                independent.uid = "independent".into();
                assert!(
                    execute(&backend, &store, Write::Create(independent.clone())).is_ok(),
                    "{operation}/{undo}: an unrelated UID goes through"
                );
                assert!(execute(&backend, &store, Write::Undo(pending.id)).is_err());
                assert_eq!(
                    store.calendar_changes().unwrap().len(),
                    changes.len() + 1,
                    "only the independent create was recorded"
                );
                // The applied independent object updates and deletes freely too.
                let made = store
                    .calendar_changes()
                    .unwrap()
                    .into_iter()
                    .find(|c| {
                        c.proposed
                            .as_ref()
                            .is_some_and(|s| s.event.uid == "independent")
                    })
                    .unwrap();
                let object = applied(&made);
                let mut edited = object.clone();
                edited.title = "Edited".into();
                assert!(execute(
                    &backend,
                    &store,
                    Write::Update {
                        event: edited,
                        revision: object.revision.clone().unwrap(),
                    }
                )
                .is_ok());
                let deleted = store
                    .calendar_changes()
                    .unwrap()
                    .into_iter()
                    .rev()
                    .find(|c| {
                        c.before
                            .as_ref()
                            .is_some_and(|s| s.event.uid == "independent")
                    })
                    .unwrap();
                let current = applied(&deleted);
                assert!(execute(
                    &backend,
                    &store,
                    Write::Delete {
                        calendar: current.calendar.clone(),
                        id: current.id.clone(),
                        revision: current.revision.clone().unwrap(),
                    }
                )
                .is_ok());
            }
        }
    }
    fn snapshots_uid(change: &CalendarChange) -> &str {
        change
            .proposed
            .as_ref()
            .or(change.before.as_ref())
            .map(|s| s.event.uid.as_str())
            .unwrap()
    }
    #[test]
    fn pending_changes_block_only_their_own_object_on_their_own_calendar() {
        use stagecoach_caldav::testing::FakeCalendar;
        let store = SqliteStore::in_memory().unwrap();
        let backend = FakeCalendar::new(
            vec![
                Calendar {
                    id: "test".into(),
                    name: "Test".into(),
                    timezone: Some("UTC".into()),
                    components: None,
                },
                Calendar {
                    id: "other".into(),
                    name: "Other".into(),
                    timezone: Some("UTC".into()),
                    components: None,
                },
            ],
            vec![],
        );
        // A queued create of one UID: its object id is known to the receipt.
        let mut queued = event();
        queued.uid = "queued".into();
        *backend.next_mutation.borrow_mut() = Some(Ok(CalendarMutation::Queued {
            object_id: "queued-obj".into(),
        }));
        let pending = execute(&backend, &store, Write::Create(queued.clone())).unwrap();
        assert_eq!(pending.calendar, "test");
        // Same UID on the same calendar: blocked, naming the receipt.
        assert!(matches!(
            execute(&backend, &store, Write::Create(queued.clone())),
            Err(CalendarError::Unverified { receipt_id, .. }) if receipt_id == pending.id
        ));
        // Deleting the object that uncertain create made is held too, by its id alone.
        assert!(matches!(
            execute(
                &backend,
                &store,
                Write::Delete {
                    calendar: "test".into(),
                    id: "queued-obj".into(),
                    revision: "\"r\"".into(),
                }
            ),
            Err(CalendarError::Unverified { receipt_id, .. }) if receipt_id == pending.id
        ));
        // Any other UID on the calendar goes through, and the same UID elsewhere too.
        let mut other_uid = event();
        other_uid.uid = "another".into();
        assert!(execute(&backend, &store, Write::Create(other_uid)).is_ok());
        let mut elsewhere = queued.clone();
        elsewhere.calendar = "other".into();
        assert!(execute(&backend, &store, Write::Create(elsewhere)).is_ok());
        assert_eq!(store.calendar_changes().unwrap().len(), 3);
        // An interrupted update holds its own object only: the same object at a fresh
        // revision is refused (the uncertain write must be reconciled first), while another
        // object on the calendar updates and deletes freely.
        let store = SqliteStore::in_memory().unwrap();
        let cal = self::backend();
        let a = applied(&execute(&cal, &store, Write::Create(event())).unwrap());
        let mut b = event();
        b.uid = "b".into();
        let b = applied(&execute(&cal, &store, Write::Create(b)).unwrap());
        let mut edited = a.clone();
        edited.title = "Edited".into();
        cal.panic_after_write.set(true);
        assert!(catch_unwind(AssertUnwindSafe(|| {
            execute(
                &cal,
                &store,
                Write::Update {
                    event: edited.clone(),
                    revision: a.revision.clone().unwrap(),
                },
            )
        }))
        .is_err());
        let pending = store
            .calendar_changes()
            .unwrap()
            .into_iter()
            .last()
            .unwrap();
        assert_eq!(pending.operation, "update");
        // Replayed with the revision it carried, or with the one the server now holds.
        let fresh = cal.get(&a.calendar, &a.id).unwrap();
        for revision in [a.revision.clone().unwrap(), fresh.revision.clone().unwrap()] {
            assert!(
                matches!(
                    execute(
                        &cal,
                        &store,
                        Write::Update {
                            event: edited.clone(),
                            revision,
                        }
                    ),
                    Err(CalendarError::Unverified { receipt_id, .. }) if receipt_id == pending.id
                ),
                "the same object is held at any revision"
            );
        }
        assert!(matches!(
            execute(
                &cal,
                &store,
                Write::Delete {
                    calendar: a.calendar.clone(),
                    id: a.id.clone(),
                    revision: fresh.revision.clone().unwrap(),
                }
            ),
            Err(CalendarError::Unverified { receipt_id, .. }) if receipt_id == pending.id
        ));
        let mut other = b.clone();
        other.title = "Other".into();
        assert!(execute(
            &cal,
            &store,
            Write::Update {
                event: other,
                revision: b.revision.clone().unwrap(),
            }
        )
        .is_ok());
        let b = cal.get(&b.calendar, &b.id).unwrap();
        assert!(execute(
            &cal,
            &store,
            Write::Delete {
                calendar: b.calendar.clone(),
                id: b.id.clone(),
                revision: b.revision.clone().unwrap(),
            }
        )
        .is_ok());
    }
    #[test]
    fn attendees_recurrence_and_stale_revision_refuse_before_any_intent_in_precedence_order() {
        // A proposal that carries attendees or recurrence, and a current object that
        // does, are refused for events and to-dos alike before an intent is recorded.
        for is_todo in [false, true] {
            let store = stagecoach_store::SqliteStore::in_memory().unwrap();
            let backend = backend();
            let fresh = if is_todo {
                super::todo_tests::todo(None)
            } else {
                event()
            };
            let c = execute(&backend, &store, Write::Create(fresh)).unwrap();
            let e = applied(&c);
            for field in ["attendees", "recurring", "override"] {
                if is_todo && field == "attendees" {
                    continue;
                }
                let mut forbidden = e.clone();
                match field {
                    "attendees" => forbidden.attendees.push(Attendee {
                        address: "mailto:guest@example.test".into(),
                        status: None,
                    }),
                    "recurring" => forbidden.recurring = true,
                    _ => forbidden.recurrence_id = Some("override".into()),
                }
                assert!(
                    execute(&backend, &store, Write::Create(forbidden.clone())).is_err(),
                    "{field}"
                );
                assert!(
                    execute(
                        &backend,
                        &store,
                        Write::Update {
                            event: forbidden.clone(),
                            revision: e.revision.clone().unwrap()
                        }
                    )
                    .is_err(),
                    "{field}"
                );
                *backend.events.borrow_mut() = vec![forbidden];
                assert!(
                    execute(
                        &backend,
                        &store,
                        Write::Delete {
                            calendar: e.calendar.clone(),
                            id: e.id.clone(),
                            revision: e.revision.clone().unwrap()
                        }
                    )
                    .is_err(),
                    "{field}"
                );
                assert!(
                    execute(&backend, &store, Write::Undo(c.id)).is_err(),
                    "{field}"
                );
                assert_eq!(store.calendar_changes().unwrap().len(), 1, "{field}");
            }
        }
        // A stale revision is reported first: the conflict wins over the attendee and
        // recurrence safety refusals, and nothing is recorded either way.
        for operation in ["update", "delete", "undo_create", "undo_update"] {
            for field in ["attendees", "recurring", "override"] {
                for stale in [true, false] {
                    let store = stagecoach_store::SqliteStore::in_memory().unwrap();
                    let backend = backend();
                    let created = execute(&backend, &store, Write::Create(event())).unwrap();
                    let mut original = created.clone();
                    let mut event = applied(&created);
                    if operation == "undo_update" {
                        event.title = "Edited".into();
                        original = execute(
                            &backend,
                            &store,
                            Write::Update {
                                event: event.clone(),
                                revision: event.revision.clone().unwrap(),
                            },
                        )
                        .unwrap();
                        event = applied(&original);
                    }
                    let write = match operation {
                        "update" => Write::Update {
                            event: event.clone(),
                            revision: event.revision.clone().unwrap(),
                        },
                        "delete" => Write::Delete {
                            calendar: event.calendar.clone(),
                            id: event.id.clone(),
                            revision: event.revision.clone().unwrap(),
                        },
                        _ => Write::Undo(original.id),
                    };
                    let count = store.calendar_changes().unwrap().len();
                    let mut current = event.clone();
                    if stale {
                        current.revision = Some("\"new-revision\"".into());
                    }
                    match field {
                        "attendees" => current.attendees.push(Attendee {
                            address: "mailto:guest@example.test".into(),
                            status: None,
                        }),
                        "recurring" => current.recurring = true,
                        _ => current.recurrence_id = Some("override".into()),
                    }
                    *backend.events.borrow_mut() = vec![current];
                    let result = execute(&backend, &store, write);
                    if stale {
                        assert!(
                            matches!(result, Err(CalendarError::Conflict(_))),
                            "{result:?}"
                        );
                    } else {
                        assert!(matches!(result, Err(CalendarError::Other(_))), "{result:?}");
                    }
                    assert_eq!(store.calendar_changes().unwrap().len(), count);
                    assert!(store
                        .calendar_change(original.id)
                        .unwrap()
                        .unwrap()
                        .undone_by
                        .is_none());
                }
            }
        }
    }
}

#[cfg(test)]
mod todo_tests {
    use super::tests::{applied, backend};
    use super::*;
    use stagecoach_store::SqliteStore;
    use stagecoach_types::calendar::Component;

    pub(super) fn todo(due: Option<&str>) -> Event {
        Event {
            id: String::new(),
            uid: "todo-durable".into(),
            recurrence_id: None,
            recurring: false,
            component: Component::Todo,
            timezone: None,
            organizer: None,
            sequence: 0,
            status: None,
            transparency: None,
            calendar: "test".into(),
            title: "Pay the invoice".into(),
            start: None,
            end: None,
            due: due.map(|d| EventTime::Date(d.into())),
            completed: None,
            priority: Some(3),
            location: None,
            description: Some("From the bank".into()),
            attendees: vec![],
            recurrence: None,
            revision: None,
            source: None,
            busy: false,
        }
    }

    #[test]
    fn durable_todo_writes_share_the_event_path_and_its_protective_trails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let store = SqliteStore::open(&path).unwrap();
        let backend = backend();
        // Create.
        let created = execute(&backend, &store, Write::Create(todo(Some("2026-11-20")))).unwrap();
        assert_eq!(created.operation, "create");
        let made = applied(&created);
        assert_eq!(made.component, Component::Todo);
        // Complete: an update of status through the same write path.
        let revision = made.revision.clone().unwrap();
        let mut done = made.clone();
        done.status = Some("COMPLETED".into());
        done.completed = Some("2026-11-19T22:00:00+00:00".into());
        let completed = execute(
            &backend,
            &store,
            Write::Update {
                event: done,
                revision,
            },
        )
        .unwrap();
        assert_eq!(completed.operation, "update");
        assert_eq!(applied(&completed).status.as_deref(), Some("COMPLETED"));
        // The backend still holds exactly one object, a to-do, occupying no time.
        assert_eq!(
            backend
                .events("test", "2026-11-01T00:00:00Z", "2026-12-01T00:00:00Z")
                .unwrap(),
            vec![]
        );
        assert_eq!(
            backend.todos("test").unwrap().todos[0].status.as_deref(),
            Some("COMPLETED")
        );
        // Undo after a reopen, exactly as events do.
        drop(store);
        let store = SqliteStore::open(&path).unwrap();
        let undone = execute(&backend, &store, Write::Undo(completed.id)).unwrap();
        let restored = applied(&undone);
        assert_eq!(restored.status, None);
        assert_eq!(restored.completed, None);
        assert_eq!(restored.uid, "todo-durable");
        assert_eq!(restored.due, Some(EventTime::Date("2026-11-20".into())));
        // A stale revision conflicts in preflight, before any intent: nothing is recorded.
        let mut edited = restored.clone();
        edited.title = "Edited".into();
        let before = store.calendar_changes().unwrap().len();
        assert!(matches!(
            execute(
                &backend,
                &store,
                Write::Update {
                    event: edited,
                    revision: "\"stale\"".into()
                }
            ),
            Err(CalendarError::Conflict(_))
        ));
        assert_eq!(store.calendar_changes().unwrap().len(), before);
        // A crash after the remote write leaves an unresolved intent that blocks replay.
        backend.panic_after_write.set(true);
        let mut second = todo(None);
        second.uid = "todo-second".into();
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            execute(&backend, &store, Write::Create(second.clone()))
        }))
        .is_err());
        let changes = store.calendar_changes().unwrap();
        let pending = changes.last().unwrap();
        assert!(pending.mutation.is_none());
        drop(store);
        let store = SqliteStore::open(&path).unwrap();
        // The same to-do again is the replay the open intent blocks, naming it...
        assert!(matches!(
            execute(&backend, &store, Write::Create(second)),
            Err(CalendarError::Unverified { receipt_id, .. }) if receipt_id == pending.id
        ));
        // ...while a different to-do on the same calendar is independent and goes through.
        let mut third = todo(None);
        third.uid = "todo-third".into();
        assert!(execute(&backend, &store, Write::Create(third)).is_ok());
    }

    #[test]
    fn prepare_detects_interrupted_queued_and_unconfirmed_writes() {
        use super::tests::event;
        for mode in ["interrupted", "queued", "unconfirmed"] {
            let store = SqliteStore::in_memory().unwrap();
            let backend = backend();
            // Seed unrelated applied history so pending_calendar_changes must filter it out.
            let mut other = event();
            other.uid = "unrelated-applied".into();
            execute(&backend, &store, Write::Create(other)).unwrap();

            let mut target = event();
            target.uid = format!("pending-{mode}");
            let mut change = CalendarChange {
                matter_edit: false,
                matter_origin: None,
                transfer_matter: None,
                restore_origin: None,
                at: None,
                set_id: Some("set-pending".into()),
                id: 0,
                calendar: "test".into(),
                operation: "create".into(),
                before: None,
                proposed: Some(CalendarSnapshot {
                    event: target.clone(),
                    source: source::render(&target, None).unwrap(),
                }),
                mutation: None,
                undo: None,
                reverses: None,
                undone_by: None,
                rejected: false,
            };
            change.id = store.begin_calendar(&change).unwrap();
            match mode {
                "interrupted" => {
                    // Leave finished = 0 to simulate a crash between begin and finish.
                }
                "queued" => {
                    change.mutation = Some(CalendarMutation::Queued {
                        object_id: "queued-obj".into(),
                    });
                    store.finish_calendar(&change).unwrap();
                }
                "unconfirmed" => {
                    change.mutation = Some(CalendarMutation::Unconfirmed { object_id: None });
                    store.finish_calendar(&change).unwrap();
                }
                _ => unreachable!(),
            }

            // The same UID again is held by the pending change, whatever its state.
            let mut next = event();
            next.uid = format!("pending-{mode}");
            let err = execute(&backend, &store, Write::Create(next)).unwrap_err();
            match err {
                CalendarError::Unverified {
                    receipt_id,
                    description,
                } => {
                    assert_eq!(receipt_id, change.id, "wrong receipt id for {mode}");
                    assert_eq!(
                        description,
                        format!(
                            "unverified calendar write to test/pending-{mode} in set set-pending"
                        )
                    );
                }
                other => panic!("expected Unverified for {mode}, got {other:?}"),
            }
            // Any other UID on the calendar is independent of that change.
            let mut independent = event();
            independent.uid = "independent-write".into();
            assert!(execute(&backend, &store, Write::Create(independent)).is_ok());
            assert_eq!(store.calendar_changes().unwrap().len(), 3);
        }
    }

    #[test]
    fn restored_target_follows_multistep_reversals_in_same_set() {
        use super::tests::event;
        let store = SqliteStore::in_memory().unwrap();
        let backend = backend();

        // Seed unrelated set history before and after to ensure set_id scoping.
        let mut noise = event();
        noise.uid = "noise-before".into();
        execute_in_set(&backend, &store, Write::Create(noise), Some("other-set")).unwrap();

        let created =
            execute_in_set(&backend, &store, Write::Create(event()), Some("set-multi")).unwrap();
        let e1 = applied(&created);

        let mut e2 = e1.clone();
        e2.title = "Step 1".into();
        let u1 = execute_in_set(
            &backend,
            &store,
            Write::Update {
                event: e2,
                revision: e1.revision.clone().unwrap(),
            },
            Some("set-multi"),
        )
        .unwrap();
        let e2_applied = applied(&u1);

        let mut e3 = e2_applied.clone();
        e3.title = "Step 2".into();
        let u2 = execute_in_set(
            &backend,
            &store,
            Write::Update {
                event: e3,
                revision: e2_applied.revision.clone().unwrap(),
            },
            Some("set-multi"),
        )
        .unwrap();

        // Reverse u2, then u1, restoring the object to created's content at a new revision.
        execute_in_set(&backend, &store, Write::Undo(u2.id), Some("undo-set")).unwrap();
        let rev_u1 =
            execute_in_set(&backend, &store, Write::Undo(u1.id), Some("undo-set")).unwrap();
        let restored = applied(&rev_u1);

        let target = restored_target(&store, &created).unwrap();
        assert_eq!(
            target,
            Some((restored.id.clone(), restored.revision.clone().unwrap()))
        );

        // Undoing the original create must succeed using the followed (id, revision).
        let undone_create =
            execute_in_set(&backend, &store, Write::Undo(created.id), Some("undo-set")).unwrap();
        assert!(matches!(
            undone_create.mutation,
            Some(CalendarMutation::Applied { .. })
        ));
    }
}

#[cfg(test)]
mod review_recurrence_tests {
    use super::tests::{applied, backend};
    use super::*;
    use stagecoach_store::SqliteStore;
    use stagecoach_types::calendar::Component;

    /// Review round 1 asked to retain this matrix: an update or delete of an object whose
    /// *source* carries recurrence is refused even when the caller's structured flags say
    /// nothing about recurrence — the authoritative source decides.
    #[test]
    fn source_recurrence_refuses_update_and_delete_for_every_property() {
        for property in ["RRULE", "RDATE", "EXRULE", "EXDATE", "RECURRENCE-ID"] {
            for operation in ["update", "delete", "undo_create", "undo_update"] {
                let store = SqliteStore::in_memory().unwrap();
                let backend = backend();
                // A plain to-do, created normally.
                let plain = Event {
                    id: String::new(),
                    uid: "recur-matrix".into(),
                    recurrence_id: None,
                    recurring: false,
                    component: Component::Todo,
                    timezone: None,
                    organizer: None,
                    sequence: 0,
                    status: None,
                    transparency: None,
                    calendar: "test".into(),
                    title: "Plain".into(),
                    start: None,
                    end: None,
                    due: Some(EventTime::Date("2026-11-20".into())),
                    completed: None,
                    priority: None,
                    location: None,
                    description: None,
                    attendees: vec![],
                    recurrence: None,
                    revision: None,
                    source: None,
                    busy: false,
                };
                let created = execute(&backend, &store, Write::Create(plain)).unwrap();
                let made = applied(&created);
                let original_id = if operation == "undo_update" {
                    let mut edited = made.clone();
                    edited.title = "Edited".into();
                    execute(
                        &backend,
                        &store,
                        Write::Update {
                            event: edited,
                            revision: made.revision.clone().unwrap(),
                        },
                    )
                    .unwrap()
                    .id
                } else {
                    created.id
                };
                // The server now holds recurrence in the source; the structured row
                // claims none (recurring=false, no recurrence_id) — the lie a bad client
                // would send. The source is authoritative and must refuse the write.
                let mut lying = made.clone();
                lying.recurring = false;
                lying.recurrence_id = None;
                lying.recurrence = None;
                lying.title = "Lies about recurrence".into();
                lying.source = lying.source.as_ref().map(|raw| {
                    raw.replace("END:VTODO", &format!("{property}:FREQ=DAILY\r\nEND:VTODO"))
                });
                *backend.events.borrow_mut() = vec![lying];
                let write = match operation {
                    "update" => Write::Update {
                        event: made.clone(),
                        revision: made.revision.clone().unwrap(),
                    },
                    "delete" => Write::Delete {
                        calendar: "test".into(),
                        id: made.id.clone(),
                        revision: made.revision.clone().unwrap(),
                    },
                    _ => Write::Undo(original_id),
                };
                let error = execute(&backend, &store, write);
                assert!(error.is_err(), "{property}/{operation} must be refused");
                // The refusal happened before any intent: no new row was recorded.
                let changes = store.calendar_changes().unwrap();
                let setup = if operation == "undo_update" { 2 } else { 1 };
                assert_eq!(
                    changes.len(),
                    setup,
                    "{property}/{operation} recorded a row for a refused write"
                );
            }
        }
    }
}
