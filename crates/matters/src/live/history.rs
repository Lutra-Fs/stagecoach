//! Calendar evidence used to reconcile matter writes with the current list contents.
use super::ListedTodos;
use stagecoach_journal::calendar::reconcile_proposal;
use stagecoach_types::{calendar::*, matter::MatterKind, OpLockGuard};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub(super) struct History {
    creates: Vec<CalendarChange>,
    updates: HashMap<TodoRevision, Vec<CalendarChange>>,
    pub reversed: BTreeSet<i64>,
    pub copies: BTreeMap<String, BTreeSet<String>>,
}

impl History {
    pub fn read(
        store: &OpLockGuard<'_>,
        read: &ListedTodos,
        roles: &BTreeMap<String, MatterKind>,
        outcome_receipts: &[i64],
        dry: bool,
    ) -> Result<Self, CalendarError> {
        let revisions: Vec<TodoRevision> = read
            .todos
            .values()
            .filter_map(|todo| {
                todo.revision.as_ref().map(|revision| TodoRevision {
                    uid: todo.uid.clone(),
                    calendar: todo.calendar.clone(),
                    id: todo.id.clone(),
                    revision: revision.clone(),
                })
            })
            .collect();
        let mut rows = store.matter_history_calendar_changes(&revisions)?;
        for change in &mut rows {
            if change.rejected || matches!(change.mutation, Some(CalendarMutation::Applied { .. }))
            {
                continue;
            }
            let Some(proposal) = &change.proposed else {
                continue;
            };
            if !roles.contains_key(&change.calendar)
                || proposal.event.component != Component::Todo
                || read.duplicates.contains(&proposal.event.uid)
            {
                continue;
            }
            if let Some(event) = read.todos.get(&proposal.event.uid) {
                if reconcile_proposal(change, event, read.complete) && !dry {
                    store.confirm_matter_step(change)?;
                }
            }
        }
        let copies = resolve_transfer_copies(store, &rows, &read.todos, read.complete, roles)?;
        let reversed = store.reversed_calendar_change_ids(outcome_receipts)?;
        let mut creates = Vec::new();
        let mut updates: HashMap<TodoRevision, Vec<CalendarChange>> = HashMap::new();
        for change in rows {
            if change.rejected {
                continue;
            }
            if change.operation == "create"
                && change
                    .proposed
                    .as_ref()
                    .is_some_and(|p| p.event.component == Component::Todo)
            {
                creates.push(change);
            } else if change.undone_by.is_none() && change.operation == "update" {
                if let Some(after) = applied(&change) {
                    if after.component == Component::Todo {
                        if let Some(revision) = &after.revision {
                            let key = TodoRevision {
                                uid: after.uid.clone(),
                                calendar: after.calendar.clone(),
                                id: after.id.clone(),
                                revision: revision.clone(),
                            };
                            updates.entry(key).or_default().push(change);
                        }
                    }
                }
            }
        }
        Ok(Self {
            creates,
            updates,
            reversed,
            copies,
        })
    }

    /// Resolve active or unresolved transfer copies without loading unrelated calendar history.
    pub fn transfer_copies(
        store: &OpLockGuard<'_>,
        read: &ListedTodos,
        roles: &BTreeMap<String, MatterKind>,
    ) -> Result<BTreeMap<String, BTreeSet<String>>, CalendarError> {
        let mut transfers = store.transfer_calendar_changes()?;
        for change in &mut transfers {
            let Some(proposal) = &change.proposed else {
                continue;
            };
            if !roles.contains_key(&change.calendar)
                || proposal.event.component != Component::Todo
                || read.duplicates.contains(&proposal.event.uid)
            {
                continue;
            }
            if let Some(event) = read.todos.get(&proposal.event.uid) {
                reconcile_proposal(change, event, read.complete);
            }
        }
        resolve_transfer_copies(store, &transfers, &read.todos, read.complete, roles)
    }

    pub fn creates(&self) -> impl DoubleEndedIterator<Item = &CalendarChange> {
        self.creates.iter()
    }

    fn updates_to<'a>(&'a self, todo: &'a Event) -> impl Iterator<Item = &'a CalendarChange> {
        let matched = todo.revision.as_ref().and_then(|revision| {
            self.updates.get(&TodoRevision {
                uid: todo.uid.clone(),
                calendar: todo.calendar.clone(),
                id: todo.id.clone(),
                revision: revision.clone(),
            })
        });
        matched.into_iter().flat_map(|rows| rows.iter().rev())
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

fn same_revision(a: &Event, b: &Event) -> bool {
    a.uid == b.uid
        && a.calendar == b.calendar
        && a.id == b.id
        && a.revision.is_some()
        && a.revision == b.revision
}

pub(super) fn applied(change: &CalendarChange) -> Option<&Event> {
    match &change.mutation {
        Some(CalendarMutation::Applied { event, .. }) => event.as_ref(),
        _ => None,
    }
}

// The stable matter id follows every transfer step, including steps whose metadata commit
// never ran. A cancelled or removed copy drops out of a complete census naturally.
fn resolve_transfer_copies(
    store: &OpLockGuard<'_>,
    transfers: &[CalendarChange],
    todos: &BTreeMap<String, Event>,
    complete: bool,
    roles: &BTreeMap<String, MatterKind>,
) -> Result<BTreeMap<String, BTreeSet<String>>, CalendarError> {
    let candidate_ids: Vec<i64> = transfers
        .iter()
        .filter(|change| {
            change.transfer_matter.is_some()
                && !change.rejected
                && change.proposed.is_some()
                && change.undone_by.is_none()
                && (!complete
                    || !roles.contains_key(&change.calendar)
                    || !matches!(change.mutation, Some(CalendarMutation::Applied { .. })))
        })
        .map(|change| change.id)
        .collect();
    let committed = if candidate_ids.is_empty() {
        BTreeSet::new()
    } else {
        store.committed_matter_step_ids(&candidate_ids)?
    };
    let mut copies = BTreeMap::new();
    for change in transfers {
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
    Ok(copies)
}
