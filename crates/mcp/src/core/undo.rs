use super::{failed, Ctx};
use crate::{confirmation::MailWorkflow, registry::FunctionError};
use stagecoach_journal::Mover;
use stagecoach_types::{self as core, calendar::Component, MailBackend, Store};
use std::sync::Mutex;

/// One undo walk. The set's records are replayed backwards: whatever was done is reversed,
/// what is still pending is discarded, what is already undone is skipped, and the first item
/// whose outcome cannot be established stops the walk with the rest untouched. The order is
/// the store's creation order (newest first), so dependencies between kinds undo correctly
/// by construction: a draft moved after it was saved is restored before it is deleted.
pub(super) struct Walk {
    /// The first uncertain item, said with a durable identity, or None.
    pub(super) stop: Option<String>,
    /// Final items that cannot be taken back (a send that went out, an attendee write).
    /// Reported, but they do not stop the walk.
    pub(super) irreversible: Vec<String>,
}
/// Name one change record with what a person can act on: the mail key for a move, the
/// outbox id for a prepared item, the event title for a calendar change. Never a row id
/// alone; ids are not how a person finds mail.
fn identity(row: &core::ChangeRecord) -> String {
    match row {
        core::ChangeRecord::Move(m) => format!("mail {}", m.key.0),
        core::ChangeRecord::Outbox(r) => format!("item {}", r.id),
        core::ChangeRecord::Calendar(c) => {
            let snapshot = c.proposed.as_ref().or(c.before.as_ref());
            let title = snapshot.map(|s| s.event.title.clone()).unwrap_or_default();
            let kind = if snapshot.is_some_and(|s| s.event.component == Component::Todo) {
                "to-do"
            } else {
                "calendar"
            };
            format!("{kind} {title}")
        }
    }
}
fn resolve_undo_scope(
    calendar: Option<&crate::calendar::Backend>,
    lists: &crate::calendar::Lists,
    roles: Option<(&str, &str)>,
    matter: bool,
) -> Result<Vec<String>, FunctionError> {
    let (action, waiting) = roles.ok_or_else(|| {
        FunctionError::CalendarRefused(
            "configure both matter lists before undoing this change".into(),
        )
    })?;
    let backend = calendar
        .ok_or(FunctionError::CalendarUnavailable)?
        .lock()
        .map_err(|_| FunctionError::CalendarFailed)?;
    let calendars = backend
        .calendars()
        .map_err(|_| FunctionError::CalendarFailed)?;
    if !matter && action == waiting {
        Ok(vec![stagecoach_matters::live::resolve_list(
            &calendars, action,
        )
        .map_err(FunctionError::CalendarRefused)?])
    } else {
        Ok(lists
            .groups
            .resolve(&calendars, action, waiting)
            .map_err(FunctionError::CalendarRefused)?
            .into_keys()
            .collect())
    }
}

/// The word the note uses for the uncertain state of one row. A reversal that itself
/// never finished is still an uncertain outcome: the mail (or event) it touched may not
/// be back, so undoing its set must say so, not skip it as history.
fn uncertain(kind: &str, what: &str) -> String {
    format!("the {kind} of {what} has an unverified outcome")
}

/// Outcome for a move row that does not need `Mover::undo`: `Some(Ok(()))` if already
/// settled, `Some(Err(reason))` if uncertain, or `None` if it still needs reversal.
fn settled_move(m: &core::MoveRecord) -> Option<Result<(), String>> {
    if m.undone_by.is_some()
        || m.state == core::MoveState::Rejected
        || (m.state == core::MoveState::Executed && m.reverses.is_some())
    {
        Some(Ok(()))
    } else if matches!(
        m.state,
        core::MoveState::Intent | core::MoveState::Unverified
    ) {
        Some(Err(uncertain(
            if m.reverses.is_some() {
                "reversal"
            } else {
                "move"
            },
            &m.key.0,
        )))
    } else {
        None
    }
}

fn undo_move(
    mail: &Mutex<Box<dyn MailBackend + Send>>,
    store: &dyn Store,
    folders: &[String],
    m: &core::MoveRecord,
    ctx: &Ctx,
) -> Result<Result<(), String>, FunctionError> {
    if let Some(outcome) = settled_move(m) {
        return Ok(outcome);
    }
    let mail = failed(mail.lock())?;
    let m = failed(store.get_move(m.id))?.ok_or(FunctionError::OperationFailed)?;
    if let Some(outcome) = settled_move(&m) {
        return Ok(outcome);
    }
    let mover =
        Mover::new(&**mail, store, folders.iter().cloned()).with_set(Some(&ctx.set_id), None);
    Ok(match mover.undo(m.id, ctx.via()) {
        Ok(o) if o.state == core::MoveState::Executed => Ok(()),
        _ => Err(format!("mail {} could not be moved back", m.key.0)),
    })
}

fn undo_move_batch(
    mail: &Mutex<Box<dyn MailBackend + Send>>,
    store: &dyn Store,
    folders: &[String],
    moves: &[core::MoveRecord],
    ctx: &Ctx,
) -> Result<Result<(), String>, FunctionError> {
    let mail = failed(mail.lock())?;
    let mut to_undo: Vec<core::MoveRecord> = Vec::with_capacity(moves.len());
    let mut trailing_uncertain: Option<String> = None;
    for row in moves {
        let m = failed(store.get_move(row.id))?.ok_or(FunctionError::OperationFailed)?;
        match settled_move(&m) {
            Some(Ok(())) => continue,
            Some(Err(reason)) => {
                trailing_uncertain = Some(reason);
                break;
            }
            None => to_undo.push(m),
        }
    }
    if !to_undo.is_empty() {
        let ids: Vec<i64> = to_undo.iter().map(|m| m.id).collect();
        let mover =
            Mover::new(&**mail, store, folders.iter().cloned()).with_set(Some(&ctx.set_id), None);
        match mover.undo_batch(&ids, ctx.via()) {
            Ok(outcomes) => {
                for (m, o) in to_undo.iter().zip(&outcomes) {
                    if o.state != core::MoveState::Executed {
                        return Ok(Err(format!("mail {} could not be moved back", m.key.0)));
                    }
                }
                if outcomes.len() < to_undo.len() {
                    return Ok(Err(format!(
                        "mail {} could not be moved back",
                        to_undo[outcomes.len()].key.0
                    )));
                }
            }
            Err(_) => {
                return Ok(Err(format!(
                    "mail {} could not be moved back",
                    to_undo[0].key.0
                )));
            }
        }
    }
    Ok(match trailing_uncertain {
        Some(reason) => Err(reason),
        None => Ok(()),
    })
}

pub(super) fn walk(
    calendar: Option<&crate::calendar::Backend>,
    lists: &crate::calendar::Lists,
    mail: &Mutex<Box<dyn MailBackend + Send>>,
    store: &dyn Store,
    folders: &[String],
    set_id: &str,
    ctx: &Ctx,
) -> Result<Walk, FunctionError> {
    let roles = lists
        .todo
        .as_deref()
        .map(|action| (action, lists.waiting.as_deref().unwrap_or(action)));
    let rows = failed(stagecoach_journal::undo_snapshot(
        store,
        set_id,
        &ctx.subject,
        chrono::Utc::now().timestamp(),
    ))?;
    let mut scope_mode = None;
    let mut todo_scope = Vec::new();
    let mut check_todo_scope = |c: &core::calendar::CalendarChange| {
        if c.undo.is_none()
            || (c.operation != "matter"
                && !c
                    .before
                    .iter()
                    .chain(&c.proposed)
                    .any(|snapshot| snapshot.event.component == Component::Todo))
        {
            return Ok(());
        }
        let matter = c.matter_edit || c.operation == "matter";
        if scope_mode != Some(matter) {
            todo_scope = resolve_undo_scope(calendar, lists, roles, matter)?;
            scope_mode = Some(matter);
        }
        if !todo_scope.contains(&c.calendar) {
            return Err(FunctionError::CalendarRefused(
                "matter set contains a to-do outside the configured lists".into(),
            ));
        }
        Ok(())
    };
    let mut stop: Option<String> = None;
    let mut irreversible: Vec<String> = Vec::new();
    let mut index = 0;
    while index < rows.len() {
        let row = &rows[index];
        let mut advance = 1;
        // One outcome per row (or contiguous reversible move batch). Ok = this row is
        // settled and needs nothing. `Err(reason)` = the walk stops here: this row's
        // outcome cannot be established, or a reversal it attempted was refused or itself
        // became uncertain.
        let step: Result<(), String> = match row {
            core::ChangeRecord::Move(m) => {
                let first = failed(store.get_move(m.id))?.ok_or(FunctionError::OperationFailed)?;
                if let Some(outcome) = settled_move(&first) {
                    outcome
                } else {
                    let mut batch = vec![first];
                    let mut seen_keys = std::collections::HashSet::new();
                    seen_keys.insert(batch[0].key.clone());
                    for next_row in &rows[index + 1..] {
                        let core::ChangeRecord::Move(next) = next_row else {
                            break;
                        };
                        let fresh = failed(store.get_move(next.id))?
                            .ok_or(FunctionError::OperationFailed)?;
                        if settled_move(&fresh).is_some()
                            || fresh.from != batch[0].from
                            || fresh.to != batch[0].to
                            || !seen_keys.insert(fresh.key.clone())
                        {
                            break;
                        }
                        batch.push(fresh);
                    }
                    advance = batch.len();
                    undo_move_batch(mail, store, folders, &batch, ctx)?
                }
            }
            core::ChangeRecord::Calendar(c) => {
                let c =
                    failed(store.calendar_change(c.id))?.ok_or(FunctionError::CalendarFailed)?;
                if c.rejected {
                    Ok(())
                } else if c.undone_by.is_some() && c.reverses.is_none() {
                    // Undone by a completed reversal: history.
                    Ok(())
                } else if c.reverses.is_some() {
                    // A reversal this set attempted earlier: only a finished one is history.
                    match c.mutation {
                        Some(core::calendar::CalendarMutation::Applied { .. }) => Ok(()),
                        _ => Err(uncertain("calendar reversal", &identity(row))),
                    }
                } else if c.undone_by.is_some() {
                    Ok(())
                } else if let Err(error) = check_todo_scope(&c) {
                    if index == 0 {
                        return Err(error);
                    }
                    Err(error.to_string())
                } else if matches!(c.undo, Some(core::calendar::CalendarUndo::Matter { .. })) {
                    let (action, waiting) = roles.ok_or(FunctionError::CalendarUnavailable)?;
                    let backend = calendar
                        .ok_or(FunctionError::CalendarUnavailable)?
                        .lock()
                        .map_err(|_| FunctionError::CalendarFailed)?;
                    stagecoach_matters::live::correct_run(
                        &**backend,
                        store,
                        action,
                        waiting,
                        &lists.groups,
                        &ctx.set_id,
                        &rows[index..],
                    )
                } else if c.transfer_matter.is_some() {
                    Err("transfer is unfinished; inspect both to-do lists".into())
                } else if c.undo.is_some() {
                    match crate::calendar::undo(calendar, c.id, store, ctx) {
                        // A reversal that itself needs confirmation (attendees appeared on
                        // the restored event) did not happen yet: never record success.
                        Ok(crate::calendar::CalendarWriteOutput::Pending(_)) => Err(format!(
                            "the calendar change to {} now waits for your confirmation before it can be undone",
                            identity(row)
                        )),
                        Ok(crate::calendar::CalendarWriteOutput::Applied(v)) if v.rejected => Err(format!(
                            "the calendar change to {} was refused",
                            identity(row)
                        )),
                        Ok(v) if v.incomplete() => Err(uncertain(
                            "calendar reversal",
                            &identity(row),
                        )),
                        Ok(_) => Ok(()),
                        Err(_) => Err(format!(
                            "the calendar change to {} could not be undone",
                            identity(row)
                        )),
                    }
                } else if matches!(
                    c.mutation,
                    Some(core::calendar::CalendarMutation::Applied { .. })
                ) {
                    // Applied without a safe reversal (attendees were invited): final, cannot
                    // be taken back. Say so and keep walking; the rest is still reversible.
                    irreversible.push(format!(
                        "the calendar change to {} cannot be undone",
                        identity(row)
                    ));
                    Ok(())
                } else {
                    // Still unresolved, queued or unconfirmed: nothing safe to do, and its
                    // outcome is not known. Stop here; a person must look.
                    Err(format!(
                        "the calendar change to {} is unfinished or unconfirmed",
                        identity(row)
                    ))
                }
            }
            core::ChangeRecord::Outbox(r) => {
                let state = r.state;
                let attempt = match state {
                    // Prepared but not done: discarding it is the reversal.
                    stagecoach_types::OutboxState::Pending => {
                        Some(crate::confirmation::discard_pending(store, ctx, &r.id).is_ok())
                    }
                    stagecoach_types::OutboxState::Saved
                        if r.kind == stagecoach_types::OutboxKind::Draft =>
                    {
                        let mail = failed(mail.lock())?;
                        Some(
                            MailWorkflow {
                                store,
                                writer: &**mail,
                            }
                            .undo_draft(ctx, &r.id)
                            .is_ok(),
                        )
                    }
                    _ => None,
                };
                match attempt {
                    None => outbox_settled(r, &mut irreversible),
                    Some(true) => Ok(()),
                    // The reversal was refused: another connection may have settled the row
                    // after the snapshot (discarded, deleted, confirmed). Its outcome now
                    // decides, read again; one still waiting for this walk is a failure.
                    Some(false) => match store.outbox(&r.id).ok().flatten() {
                        Some(now) if now.state != r.state => {
                            outbox_settled(&now, &mut irreversible)
                        }
                        _ if r.kind == stagecoach_types::OutboxKind::Draft => {
                            Err(format!("the draft {} could not be deleted", r.id))
                        }
                        _ => Err(format!("the send {} could not be discarded", r.id)),
                    },
                }
            }
        };
        if let Err(reason) = step {
            stop = Some(reason);
            break;
        }
        index += advance;
    }
    Ok(Walk { stop, irreversible })
}
pub(super) struct SingleOutcome {
    pub(super) set_id: Option<String>,
    pub(super) walk: Walk,
}

pub(super) enum SingleTarget {
    Move(i64),
    Change(i64),
    Pending(String),
}

/// Undo a single reversible record without closing or reversing sibling rows in its set.
pub(super) fn single(
    calendar: Option<&crate::calendar::Backend>,
    lists: &crate::calendar::Lists,
    mail: &Mutex<Box<dyn MailBackend + Send>>,
    store: &dyn Store,
    folders: &[String],
    target: SingleTarget,
    ctx: &Ctx,
) -> Result<SingleOutcome, FunctionError> {
    let roles = lists
        .todo
        .as_deref()
        .map(|action| (action, lists.waiting.as_deref().unwrap_or(action)));
    let mut irreversible = Vec::new();
    match target {
        SingleTarget::Move(move_id) => {
            if move_id <= 0 {
                return Err(FunctionError::InvalidArguments);
            }
            let m = failed(store.get_move(move_id))?.ok_or(FunctionError::InvalidArguments)?;
            let source_set = m.set_id.clone();
            let stop = undo_move(mail, store, folders, &m, ctx)?.err();
            Ok(SingleOutcome {
                set_id: source_set,
                walk: Walk { stop, irreversible },
            })
        }
        SingleTarget::Change(change_id) => {
            if change_id <= 0 {
                return Err(FunctionError::InvalidArguments);
            }
            let c =
                failed(store.calendar_change(change_id))?.ok_or(FunctionError::InvalidArguments)?;
            let source_set = c.set_id.clone();
            let row = core::ChangeRecord::Calendar(c.clone());
            // Claimed `matter_edit` child steps must be undone through their parent matter receipt.
            if c.matter_edit && c.undone_by.is_none() && !c.rejected {
                let claimed = failed(store.calendar_changes())?.into_iter().any(|other| {
                    other.set_id == c.set_id
                        && matches!(
                            &other.undo,
                            Some(core::calendar::CalendarUndo::Matter { steps, .. })
                                if steps.contains(&c.id)
                        )
                });
                if claimed {
                    return Err(FunctionError::CalendarRefused(
                        "undo the parent matter change instead of its internal to-do step".into(),
                    ));
                }
            }
            let check_scope = || {
                if c.undo.is_none()
                    || (c.operation != "matter"
                        && !c
                            .before
                            .iter()
                            .chain(&c.proposed)
                            .any(|snapshot| snapshot.event.component == Component::Todo))
                {
                    return Ok(());
                }
                let matter = c.matter_edit || c.operation == "matter";
                let scope = resolve_undo_scope(calendar, lists, roles, matter)?;
                if !scope.contains(&c.calendar) {
                    return Err(FunctionError::CalendarRefused(
                        "matter set contains a to-do outside the configured lists".into(),
                    ));
                }
                Ok(())
            };
            let stop = if c.rejected || (c.undone_by.is_some() && c.reverses.is_none()) {
                None
            } else if c.reverses.is_some() {
                match c.mutation {
                    Some(core::calendar::CalendarMutation::Applied { .. }) => None,
                    _ => Some(uncertain("calendar reversal", &identity(&row))),
                }
            } else if c.undone_by.is_some() {
                None
            } else {
                check_scope()?;
                if matches!(c.undo, Some(core::calendar::CalendarUndo::Matter { .. })) {
                    let (action, waiting) = roles.ok_or(FunctionError::CalendarUnavailable)?;
                    let backend = calendar
                        .ok_or(FunctionError::CalendarUnavailable)?
                        .lock()
                        .map_err(|_| FunctionError::CalendarFailed)?;
                    stagecoach_matters::live::correct_single(
                        &**backend,
                        store,
                        action,
                        waiting,
                        &lists.groups,
                        &ctx.set_id,
                        c.id,
                    )
                    .err()
                } else if c.transfer_matter.is_some() {
                    Some("transfer is unfinished; inspect both to-do lists".into())
                } else if c.undo.is_some() {
                    match crate::calendar::undo(calendar, c.id, store, ctx) {
                        Ok(crate::calendar::CalendarWriteOutput::Pending(_)) => Some(format!(
                            "the calendar change to {} now waits for your confirmation before it can be undone",
                            identity(&row)
                        )),
                        Ok(crate::calendar::CalendarWriteOutput::Applied(v)) if v.rejected => {
                            Some(format!("the calendar change to {} was refused", identity(&row)))
                        }
                        Ok(v) if v.incomplete() => {
                            Some(uncertain("calendar reversal", &identity(&row)))
                        }
                        Ok(_) => None,
                        Err(_) => Some(format!(
                            "the calendar change to {} could not be undone",
                            identity(&row)
                        )),
                    }
                } else if matches!(
                    c.mutation,
                    Some(core::calendar::CalendarMutation::Applied { .. })
                ) {
                    irreversible.push(format!(
                        "the calendar change to {} cannot be undone",
                        identity(&row)
                    ));
                    None
                } else {
                    Some(format!(
                        "the calendar change to {} is unfinished or unconfirmed",
                        identity(&row)
                    ))
                }
            };
            Ok(SingleOutcome {
                set_id: source_set,
                walk: Walk { stop, irreversible },
            })
        }
        SingleTarget::Pending(pending_id) => {
            if pending_id.trim().is_empty() {
                return Err(FunctionError::InvalidArguments);
            }
            let r = failed(store.outbox(&pending_id))?
                .filter(|r| r.subject == ctx.subject)
                .ok_or(FunctionError::InvalidArguments)?;
            let source_set = Some(r.set_id.clone());
            let state = r.state;
            let attempt = match state {
                stagecoach_types::OutboxState::Pending => {
                    Some(crate::confirmation::discard_pending(store, ctx, &r.id).is_ok())
                }
                stagecoach_types::OutboxState::Saved
                    if r.kind == stagecoach_types::OutboxKind::Draft =>
                {
                    let mail = failed(mail.lock())?;
                    Some(
                        MailWorkflow {
                            store,
                            writer: &**mail,
                        }
                        .undo_draft(ctx, &r.id)
                        .is_ok(),
                    )
                }
                _ => None,
            };
            let res = match attempt {
                None => outbox_settled(&r, &mut irreversible),
                Some(true) => Ok(()),
                Some(false) => match store.outbox(&r.id).ok().flatten() {
                    Some(now) if now.state != r.state => outbox_settled(&now, &mut irreversible),
                    _ if r.kind == stagecoach_types::OutboxKind::Draft => {
                        Err(format!("the draft {} could not be deleted", r.id))
                    }
                    _ => Err(format!("the send {} could not be discarded", r.id)),
                },
            };
            Ok(SingleOutcome {
                set_id: source_set,
                walk: Walk {
                    stop: res.err(),
                    irreversible,
                },
            })
        }
    }
}

/// The outcome of an outbox row in a state the walk does not act on: terminal rows are
/// history, a sent one is final (said, and the walk goes on), anything in flight stops the
/// walk because a person must look.
fn outbox_settled(r: &core::OutboxRecord, irreversible: &mut Vec<String>) -> Result<(), String> {
    use stagecoach_types::OutboxState as S;
    match r.state {
        S::Deleted | S::Discarded | S::Rejected => Ok(()),
        S::Confirmed => {
            irreversible.push(match crate::confirmation::sealed_contents(r) {
                Some(crate::confirmation::Sealed::Send(d)) if !d.subject.is_empty() => {
                    format!("“{}” was sent and cannot be unsent", d.subject)
                }
                _ => "a send in this set went out and cannot be unsent".into(),
            });
            Ok(())
        }
        s if s.is_submitted() => Err(format!("the send {} may already have gone out", r.id)),
        _ => Err(format!("the item {} has an unverified outcome", r.id)),
    }
}
