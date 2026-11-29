//! Calendar evidence used to reconcile matter writes with the current list contents.
use super::ListedTodos;
use stagecoach_journal::calendar::reconcile_proposal;
use stagecoach_types::{calendar::*, matter::MatterKind, OpLockGuard};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct History {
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
        let mut changes = store.calendar_changes()?;
        for change in &mut changes {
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
