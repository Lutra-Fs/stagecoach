use super::{failed, Ctx};
use crate::{confirmation::MailWorkflow, registry::FunctionError};
use stagecoach_journal::Mover;
use stagecoach_types::{self as core, calendar::Component};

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
// Both run and undo charge only records the undo walk can act on.
pub(crate) fn undoable(row: &core::ChangeRecord) -> bool {
    match row {
        core::ChangeRecord::Move(m) => {
            m.state == core::MoveState::Executed && m.undone_by.is_none()
        }
        // Only actionable reversals count: a refused, already-undone or snapshot-less
        // calendar change is not something this walk can reverse.
        core::ChangeRecord::Calendar(c) => !c.rejected && c.undone_by.is_none() && c.undo.is_some(),
        core::ChangeRecord::Outbox(r) => {
            let state = stagecoach_store::OutboxState::parse(&r.state);
            matches!(state, Some(stagecoach_store::OutboxState::Pending))
                || (r.kind == "draft"
                    && matches!(state, Some(stagecoach_store::OutboxState::Saved)))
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

pub(super) fn walk(
    calendar: Option<&crate::calendar::Backend>,
    lists: &crate::calendar::Lists,
    workflow: &MailWorkflow<'_>,
    folders: &[String],
    set_id: &str,
    ctx: &Ctx,
) -> Result<Walk, FunctionError> {
    let store = workflow.store;
    let mail = workflow.writer;
    let roles = lists
        .todo
        .as_deref()
        .map(|action| (action, lists.waiting.as_deref().unwrap_or(action)));
    // Close the set before reading it: from here on no new confirmable outbox row can join
    // it (the store refuses), so an edit of a pending item in this set cannot land a fresh
    // confirmable replacement after this walk. Rows that committed earlier are in the
    // snapshot below and get discarded by it. Durable, so it holds across processes.
    let lock = failed(store.lock())?;
    failed(stagecoach_store::close_set(
        store,
        set_id,
        &ctx.subject,
        chrono::Utc::now().timestamp(),
    ))?;
    let rows = failed(store.changes(Some(set_id), &ctx.subject))?;
    drop(lock);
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
    if rows.iter().filter(|row| undoable(row)).count() > core::SET_CAPACITY {
        return Err(FunctionError::InvalidArguments);
    }
    // The word the note uses for the uncertain state of one row. A reversal that itself
    // never finished is still an uncertain outcome: the mail (or event) it touched may not
    // be back, so undoing its set must say so, not skip it as history.
    fn uncertain(kind: &str, what: &str) -> String {
        format!("the {kind} of {what} has an unverified outcome")
    }
    let mut stop: Option<String> = None;
    let mut irreversible: Vec<String> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        // One outcome per row. Ok = this row is settled and needs nothing. `Err(reason)`
        // = the walk stops here: this row's outcome cannot be established, or a reversal
        // it attempted was refused or itself became uncertain.
        let step: Result<(), String> = match row {
            core::ChangeRecord::Move(m) => {
                if m.undone_by.is_some() {
                    // Undone by a completed reversal: history, nothing to do.
                    Ok(())
                } else if m.state == core::MoveState::Rejected {
                    // Nothing was attempted; a refusal changed nothing.
                    Ok(())
                } else if m.reverses.is_some() {
                    // A reversal this set attempted earlier. Its own outcome decides:
                    // executed reversals are history, anything else is unresolved mail.
                    match m.state {
                        core::MoveState::Executed => Ok(()),
                        _ => Err(uncertain("reversal", &m.key.0)),
                    }
                } else {
                    match m.state {
                        core::MoveState::Executed => {
                            let mover = Mover::new(mail, store, folders.iter().cloned())
                                .with_set(Some(&ctx.set_id), None);
                            match mover.undo(m.id, "mcp") {
                                Ok(o) if o.state == core::MoveState::Executed => Ok(()),
                                _ => Err(format!("mail {} could not be moved back", m.key.0)),
                            }
                        }
                        // Intent/Unverified: the mail's place is unknown; a person must look.
                        _ => Err(uncertain("move", &m.key.0)),
                    }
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
                    match crate::calendar::undo(calendar, store, c.id, workflow, ctx) {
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
                let state = stagecoach_store::OutboxState::parse(&r.state);
                let attempt = match state {
                    // Prepared but not done: discarding it is the reversal.
                    Some(stagecoach_store::OutboxState::Pending) => {
                        Some(workflow.discard_pending(&ctx.subject, &r.id).is_ok())
                    }
                    Some(stagecoach_store::OutboxState::Saved) if r.kind == "draft" => {
                        Some(workflow.undo_draft(&ctx.subject, &r.id).is_ok())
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
                        _ if r.kind == "draft" => {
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
    }
    Ok(Walk { stop, irreversible })
}
/// The outcome of an outbox row in a state the walk does not act on: terminal rows are
/// history, a sent one is final (said, and the walk goes on), anything in flight stops the
/// walk because a person must look.
fn outbox_settled(r: &core::OutboxRecord, irreversible: &mut Vec<String>) -> Result<(), String> {
    use stagecoach_store::OutboxState as S;
    match S::parse(&r.state) {
        Some(S::Deleted | S::Discarded | S::Rejected) => Ok(()),
        Some(S::Confirmed) => {
            irreversible.push(match crate::confirmation::sealed_contents(r) {
                Some(crate::confirmation::Sealed::Send(d)) if !d.subject.is_empty() => {
                    format!("“{}” was sent and cannot be unsent", d.subject)
                }
                _ => "a send in this set went out and cannot be unsent".into(),
            });
            Ok(())
        }
        Some(s) if s.is_submitted() => Err(format!("the send {} may already have gone out", r.id)),
        _ => Err(format!("the item {} has an unverified outcome", r.id)),
    }
}
