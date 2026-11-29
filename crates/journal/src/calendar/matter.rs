//! Calendar evidence used to reconcile matter writes with the current list contents.
use super::*;
use stagecoach_calendula::todo::lists::ListedTodos;
use stagecoach_types::matter::MatterKind;
use std::collections::{BTreeMap, BTreeSet};

pub struct History {
    changes: Vec<CalendarChange>,
    pub reversed: BTreeSet<i64>,
    pub copies: BTreeMap<String, BTreeSet<String>>,
}

impl History {
    pub fn read(
        store: &OpLockGuard<'_>,
        read: &ListedTodos,
        roles: &BTreeMap<String, MatterKind>,
        dry: bool,
    ) -> Result<Self, CalendarError> {
        let mut changes = storage(store.calendar_changes())?;
        for change in &mut changes {
            let Some(proposal) = &change.proposed else {
                continue;
            };
            if change.rejected
                || !roles.contains_key(&change.calendar)
                || matches!(change.mutation, Some(CalendarMutation::Applied { .. }))
                || proposal.event.component != Component::Todo
                || read.duplicates.contains(&proposal.event.uid)
            {
                continue;
            }
            if let Some(event) = read.todos.get(&proposal.event.uid) {
                if reconcile_matter_step(change, event.clone()) && !dry {
                    storage(store.confirm_matter_step(change))?;
                }
            }
        }
        let copies = transfer_copies(&changes, &read.todos, read.complete, roles);
        let reversed = changes
            .iter()
            .filter(|c| c.undone_by.is_some())
            .map(|c| c.id)
            .collect();
        Ok(Self {
            changes,
            reversed,
            copies,
        })
    }

    pub fn creates(&self) -> impl DoubleEndedIterator<Item = &CalendarChange> {
        self.changes
            .iter()
            .filter(|c| c.operation == "create" && !c.rejected)
    }

    fn updates_to<'a>(&'a self, todo: &'a Event) -> impl Iterator<Item = &'a CalendarChange> {
        self.changes.iter().rev().filter(move |c| {
            !c.rejected
                && c.undone_by.is_none()
                && c.operation == "update"
                && applied(c).is_some_and(|after| same_revision(after, todo))
        })
    }

    // A recovered edit can arrive before its mail metadata commits. Match both ends.
    pub fn expected_fields<'a>(&'a self, old: &'a Event, todo: &'a Event) -> &'a Event {
        self.updates_to(todo)
            .find_map(|c| {
                let before = &c.before.as_ref()?.event;
                (c.matter_edit && same_revision(old, before)).then_some(&c.proposed.as_ref()?.event)
            })
            .unwrap_or(old)
    }

    pub fn closure_receipt(&self, todo: &Event) -> Option<i64> {
        self.updates_to(todo).find_map(|c| {
            let before = &c.before.as_ref()?.event;
            (c.reverses.is_none()
                && applied(c)?.status == todo.status
                && !matches!(before.status.as_deref(), Some("COMPLETED" | "CANCELLED")))
            .then_some(c.id)
        })
    }
}

/// Matters follow the proposed UID even when the destination list changes.
pub fn check_create(changes: &[CalendarChange], uid: &str) -> Result<(), CalendarError> {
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

fn same_revision(a: &Event, b: &Event) -> bool {
    a.uid == b.uid
        && a.calendar == b.calendar
        && a.id == b.id
        && a.revision.is_some()
        && a.revision == b.revision
}

pub fn applied(change: &CalendarChange) -> Option<&Event> {
    match &change.mutation {
        Some(CalendarMutation::Applied { event, .. }) => event.as_ref(),
        _ => None,
    }
}

// The stable matter id follows every transfer step, including steps whose metadata commit
// never ran. A cancelled or removed copy drops out of a complete census naturally.
fn transfer_copies(
    changes: &[CalendarChange],
    todos: &BTreeMap<String, Event>,
    complete: bool,
    roles: &BTreeMap<String, MatterKind>,
) -> BTreeMap<String, BTreeSet<String>> {
    let committed: BTreeSet<_> = changes
        .iter()
        .filter_map(|c| match &c.undo {
            Some(CalendarUndo::Matter {
                steps: Some(ids), ..
            }) => Some(ids),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    let mut copies = BTreeMap::new();
    for change in changes {
        let (Some(owner), Some(proposal)) = (&change.transfer_matter, &change.proposed) else {
            continue;
        };
        if change.rejected {
            continue;
        }
        let uid = &proposal.event.uid;
        let active = todos
            .get(uid)
            .is_some_and(|e| e.status.as_deref() != Some("CANCELLED"));
        let unresolved = change.undone_by.is_none()
            && !committed.contains(&change.id)
            && (!complete
                || !roles.contains_key(&change.calendar)
                || !matches!(change.mutation, Some(CalendarMutation::Applied { .. })));
        if active || unresolved {
            copies
                .entry(owner.clone())
                .or_insert_with(BTreeSet::new)
                .insert(uid.clone());
        }
    }
    copies
}

/// Resolve a previously journalled matter step from the exact proposed calendar source.
fn reconcile_matter_step(change: &mut CalendarChange, event: Event) -> bool {
    let result = match &change.proposed {
        Some(proposed)
            if event.calendar == change.calendar
                && event
                    .revision
                    .as_deref()
                    .is_some_and(|r| validate_revision(r).is_ok())
                && match &change.mutation {
                    Some(CalendarMutation::Queued { object_id })
                    | Some(CalendarMutation::Unconfirmed {
                        object_id: Some(object_id),
                    }) => &event.id == object_id,
                    _ => true,
                }
                && event.uid == proposed.event.uid
                && event
                    .source
                    .as_deref()
                    .is_some_and(|raw| source::equivalent(raw, &proposed.source)) =>
        {
            CalendarMutation::Applied {
                object_id: event.id.clone(),
                event: Some(event),
            }
        }
        _ => return false,
    };
    attach_undo(change, &result);
    change.mutation = Some(result);
    true
}

/// Apply the calendar side of an intake edit or forward correction while the caller holds the lock.
pub fn edit(
    backend: &dyn CalendarBackend,
    store: &OpLockGuard<'_>,
    set: &str,
    uid: &str,
    before: Option<&Event>,
    wanted: Event,
    origin: Option<MatterOrigin>,
) -> Result<(Vec<i64>, Event), CalendarError> {
    let mut steps = Vec::new();
    let update = |event: Event, old: &Event| -> Result<Write, CalendarError> {
        Ok(Write::Update {
            event,
            revision: old
                .revision
                .clone()
                .ok_or_else(|| CalendarError::Other("missing to-do revision".into()))?,
        })
    };
    let transfer = before.filter(|e| e.calendar != wanted.calendar);
    if let Some(old) = transfer {
        if backend.get_object(&old.calendar, &old.id)?.revision != old.revision {
            return Err(CalendarError::Conflict(
                "source to-do changed; refresh both lists".into(),
            ));
        }
    }
    let write = match before {
        Some(old) if transfer.is_none() => update(wanted, old)?,
        _ if wanted.source.is_some() => Write::CopyTodo(wanted),
        _ => Write::Create(wanted),
    };
    let owner = transfer.map(|_| uid);
    let submit = |write, origin| {
        let receipt = execute_step_locked(
            backend,
            store,
            write,
            false,
            Some(set),
            Some(MatterStep {
                transfer: owner,
                origin,
            }),
        )?;
        match receipt.mutation {
            Some(CalendarMutation::Applied {
                event: Some(mut event),
                ..
            }) => {
                event.source = receipt.proposed.map(|s| s.source);
                Ok((receipt.id, event))
            }
            _ => Err(receipt.unverified_error()),
        }
    };
    let (receipt, event) = submit(write, origin)?;
    steps.push(receipt);
    if let Some(old) = transfer {
        let mut cancelled = old.clone();
        cancelled.status = Some("CANCELLED".into());
        cancelled.completed = None;
        steps.push(submit(update(cancelled, old)?, None)?.0);
    }
    Ok((steps, event))
}
