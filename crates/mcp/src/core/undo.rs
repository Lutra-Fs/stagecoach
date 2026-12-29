use super::{failed, Ctx};
use crate::{confirmation::MailWorkflow, registry::FunctionError};
use stagecoach_journal::Mover;
use stagecoach_types::{self as core, calendar::Component, MailBackend, Store};
use std::sync::Mutex;

/// One undo walk. The set's records are replayed backwards: whatever was done is reversed,
/// what is still pending is discarded, what is already undone is skipped. The order is the
/// store's creation order (newest first), so dependencies between kinds undo correctly by
/// construction: a draft moved after it was saved is restored before it is deleted.
///
/// The walk's stride is the surface's. The terminal `undo` stops at the first item whose
/// outcome cannot be established and leaves the rest untouched, naming that one item. The
/// MCP `act` walk reverses every independent item: an item it cannot settle is reported,
/// the later rows that depend on it (the same mail, the same calendar object, the same
/// draft) are left alone and reported too, and everything else is still reversed.
pub(super) struct Walk {
    /// The items the walk could not settle, in walk order, each said with a durable
    /// identity: the blocking ones, then the rows left alone because they depend on them.
    pub(super) blocked: Vec<String>,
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

/// What a row's reversal acts on, for dependencies between rows: a move acts on a mail key,
/// a calendar change on one calendar object, a saved draft on the mail it is (the move of
/// that mail is restored before the draft is deleted), and any other prepared item on itself.
/// `MatterCorrection` is the one correction of the set's whole matter history: when it
/// stops at a change that intervened, every matter row after that point waits for review.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Subject {
    Mail(core::MailKey),
    Calendar(String, String),
    Item(String),
    MatterCorrection,
}
fn subject(row: &core::ChangeRecord) -> Subject {
    match row {
        core::ChangeRecord::Move(m) => Subject::Mail(m.key.clone()),
        core::ChangeRecord::Calendar(c) => {
            let uid = c
                .proposed
                .iter()
                .chain(&c.before)
                .find_map(|s| (!s.event.uid.is_empty()).then(|| s.event.uid.clone()))
                .unwrap_or_else(|| format!("change {}", c.id));
            Subject::Calendar(c.calendar.clone(), uid)
        }
        core::ChangeRecord::Outbox(r) => r
            .backend_id
            .as_deref()
            .and_then(|saved| serde_json::from_str::<core::SavedDraft>(saved).ok())
            .map(|saved| Subject::Mail(saved.key))
            .unwrap_or_else(|| Subject::Item(r.id.clone())),
    }
}
/// Why the reversal of `row` must wait: the newer change to what it acts on did not come
/// back, or the correction of the set's matters stopped before it.
fn waiting_on(
    row: &core::ChangeRecord,
    unsettled: &std::collections::HashSet<Subject>,
) -> Option<&'static str> {
    if unsettled.contains(&subject(row)) {
        return Some("a newer change to it could not be reversed");
    }
    let matter = match row {
        core::ChangeRecord::Calendar(c) => {
            matches!(c.undo, Some(core::calendar::CalendarUndo::Matter { .. })) || c.matter_edit
        }
        _ => false,
    };
    (matter && unsettled.contains(&Subject::MatterCorrection))
        .then_some("the correction of this set's matters stopped at a newer change; review the set")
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
    let mover = undo_mover(&**mail, store, folders, ctx);
    Ok(match mover.undo(m.id, ctx.via()) {
        Ok(o) if o.state == core::MoveState::Executed => Ok(()),
        _ => Err(format!("mail {} could not be moved back", m.key.0)),
    })
}

/// The mover an undo uses. An MCP undo is a person's explicit request: it may take flagged
/// mail out of Inbox, and its batches reverse every independent move instead of stopping at
/// the first refusal. The terminal `undo` keeps the automation rules.
fn undo_mover<'a>(
    mail: &'a dyn MailBackend,
    store: &'a dyn Store,
    folders: &[String],
    ctx: &'a Ctx,
) -> Mover<'a> {
    Mover::new(mail, store, folders.iter().cloned())
        .allow_flagged(ctx.is_mcp())
        .resilient_undo(ctx.is_mcp())
        .with_set(Some(&ctx.set_id), None)
}

/// Reverse one run of move rows newest first. One result per row, in order: `Ok` for a row
/// that is settled or was just reversed, `Err(reason)` for one whose reversal was refused or
/// whose outcome is uncertain. Rows are read fresh right before they are acted on. The
/// stopping walk (`cli`) breaks at its first uncertain row and its batch at its first
/// refusal, so rows after that point were left untouched; they read as the refusal they are.
fn undo_move_batch(
    mail: &Mutex<Box<dyn MailBackend + Send>>,
    store: &dyn Store,
    folders: &[String],
    moves: &[core::MoveRecord],
    ctx: &Ctx,
) -> Result<Vec<Result<(), String>>, FunctionError> {
    let mail = failed(mail.lock())?;
    let mut results: Vec<Option<Result<(), String>>> = vec![None; moves.len()];
    let mut to_undo = Vec::with_capacity(moves.len());
    for (at, row) in moves.iter().enumerate() {
        let m = failed(store.get_move(row.id))?.ok_or(FunctionError::OperationFailed)?;
        match settled_move(&m) {
            Some(Ok(())) => results[at] = Some(Ok(())),
            Some(Err(reason)) => {
                results[at] = Some(Err(reason));
                if !ctx.is_mcp() {
                    break;
                }
            }
            None => to_undo.push((at, m)),
        }
    }
    if !to_undo.is_empty() {
        let ids: Vec<i64> = to_undo.iter().map(|(_, m)| m.id).collect();
        let mover = undo_mover(&**mail, store, folders, ctx);
        let not_moved = |m: &core::MoveRecord| format!("mail {} could not be moved back", m.key.0);
        match mover.undo_batch(&ids, ctx.via()) {
            Ok(outcomes) => {
                for ((at, m), o) in to_undo.iter().zip(&outcomes) {
                    results[*at] = Some(if o.state == core::MoveState::Executed {
                        Ok(())
                    } else {
                        Err(not_moved(m))
                    });
                }
                for (at, m) in to_undo.iter().skip(outcomes.len()) {
                    results[*at] = Some(Err(not_moved(m)));
                }
            }
            Err(_) => {
                let (at, m) = &to_undo[0];
                results[*at] = Some(Err(not_moved(m)));
            }
        }
    }
    Ok(results
        .into_iter()
        .zip(moves)
        .map(|(r, m)| r.unwrap_or_else(|| Err(format!("mail {} could not be moved back", m.key.0))))
        .collect())
}

/// One row the walk could not settle: what it acts on, so the rows that depend on it are
/// left alone, and the words that say why.
struct Blocked {
    subject: Subject,
    reason: String,
}
fn blocked(row: &core::ChangeRecord, reason: impl Into<String>) -> Vec<Blocked> {
    vec![Blocked {
        subject: subject(row),
        reason: reason.into(),
    }]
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
    let resilient = ctx.is_mcp();
    let mut notes: Vec<String> = Vec::new();
    let mut irreversible: Vec<String> = Vec::new();
    let mut unsettled: std::collections::HashSet<Subject> = std::collections::HashSet::new();
    let mut index = 0;
    while index < rows.len() {
        let row = &rows[index];
        // A row whose subject is already unsettled depends on a newer change that did not
        // come back: its own reversal would act on a state that is not what the set left.
        if let Some(why) = resilient.then(|| waiting_on(row, &unsettled)).flatten() {
            notes.push(format!("skipped {}: {why}", identity(row)));
            index += 1;
            continue;
        }
        let mut advance = 1;
        // What this row (or contiguous reversible move run) left unsettled. Empty = settled
        // and needs nothing more. The stopping walk takes the first and halts; the resilient
        // walk remembers each subject and goes on.
        let step: Vec<Blocked> = match row {
            core::ChangeRecord::Move(m) => {
                let first = failed(store.get_move(m.id))?.ok_or(FunctionError::OperationFailed)?;
                if let Some(outcome) = settled_move(&first) {
                    outcome.err().map(|r| blocked(row, r)).unwrap_or_default()
                } else {
                    let mut batch = vec![first];
                    let mut seen_keys = std::collections::HashSet::new();
                    seen_keys.insert(batch[0].key.clone());
                    for next_row in &rows[index + 1..] {
                        let core::ChangeRecord::Move(next) = next_row else {
                            break;
                        };
                        if resilient && waiting_on(next_row, &unsettled).is_some() {
                            break;
                        }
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
                    let results = undo_move_batch(mail, store, folders, &batch, ctx)?;
                    batch
                        .iter()
                        .zip(results)
                        .filter_map(|(m, result)| {
                            result.err().map(|reason| Blocked {
                                subject: Subject::Mail(m.key.clone()),
                                reason,
                            })
                        })
                        .collect()
                }
            }
            core::ChangeRecord::Calendar(c) => {
                let c =
                    failed(store.calendar_change(c.id))?.ok_or(FunctionError::CalendarFailed)?;
                let row = core::ChangeRecord::Calendar(c.clone());
                if c.rejected {
                    Vec::new()
                } else if c.undone_by.is_some() && c.reverses.is_none() {
                    // Undone by a completed reversal: history.
                    Vec::new()
                } else if c.reverses.is_some() {
                    // A reversal this set attempted earlier: only a finished one is history.
                    match c.mutation {
                        Some(core::calendar::CalendarMutation::Applied { .. }) => Vec::new(),
                        _ => blocked(&row, uncertain("calendar reversal", &identity(&row))),
                    }
                } else if c.undone_by.is_some() {
                    Vec::new()
                } else if let Err(error) = check_todo_scope(&c) {
                    if index == 0 {
                        return Err(error);
                    }
                    blocked(&row, error.to_string())
                } else if matches!(c.undo, Some(core::calendar::CalendarUndo::Matter { .. })) {
                    let (action, waiting) = roles.ok_or(FunctionError::CalendarUnavailable)?;
                    let backend = calendar
                        .ok_or(FunctionError::CalendarUnavailable)?
                        .lock()
                        .map_err(|_| FunctionError::CalendarFailed)?;
                    // One correction covers the whole remaining matter history: when it
                    // stops at a change that intervened, every matter row after this one
                    // waits for review, whatever to-do it belongs to.
                    stagecoach_matters::live::correct_run(
                        &**backend,
                        store,
                        action,
                        waiting,
                        &lists.groups,
                        &ctx.set_id,
                        &rows[index..],
                    )
                    .err()
                    .map(|reason| Blocked {
                        subject: Subject::MatterCorrection,
                        reason,
                    })
                    .into_iter()
                    .collect()
                } else if c.transfer_matter.is_some() {
                    blocked(&row, "transfer is unfinished; inspect both to-do lists")
                } else if c.undo.is_some() {
                    match crate::calendar::undo(calendar, c.id, store, ctx) {
                        // A reversal that itself needs confirmation (attendees appeared on
                        // the restored event) did not happen yet: never record success.
                        Ok(crate::calendar::CalendarWriteOutput::Pending(_)) => blocked(
                            &row,
                            format!(
                                "the calendar change to {} now waits for your confirmation before it can be undone",
                                identity(&row)
                            ),
                        ),
                        Ok(crate::calendar::CalendarWriteOutput::Applied(v)) if v.rejected => blocked(
                            &row,
                            format!("the calendar change to {} was refused", identity(&row)),
                        ),
                        Ok(v) if v.incomplete() => {
                            blocked(&row, uncertain("calendar reversal", &identity(&row)))
                        }
                        Ok(_) => Vec::new(),
                        Err(_) => blocked(
                            &row,
                            format!(
                                "the calendar change to {} could not be undone",
                                identity(&row)
                            ),
                        ),
                    }
                } else if matches!(
                    c.mutation,
                    Some(core::calendar::CalendarMutation::Applied { .. })
                ) {
                    // Applied without a safe reversal (attendees were invited): final, cannot
                    // be taken back. Say so and keep walking; the rest is still reversible.
                    irreversible.push(format!(
                        "the calendar change to {} cannot be undone",
                        identity(&row)
                    ));
                    Vec::new()
                } else {
                    // Still unresolved, queued or unconfirmed: nothing safe to do, and its
                    // outcome is not known. A person must look.
                    blocked(
                        &row,
                        format!(
                            "the calendar change to {} is unfinished or unconfirmed",
                            identity(&row)
                        ),
                    )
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
                    None => outbox_settled(r, &mut irreversible)
                        .err()
                        .map(|reason| blocked(row, reason))
                        .unwrap_or_default(),
                    Some(true) => Vec::new(),
                    // The reversal was refused: another connection may have settled the row
                    // after the snapshot (discarded, deleted, confirmed). Its outcome now
                    // decides, read again; one still waiting for this walk is a failure.
                    Some(false) => match store.outbox(&r.id).ok().flatten() {
                        Some(now) if now.state != r.state => {
                            outbox_settled(&now, &mut irreversible)
                                .err()
                                .map(|reason| blocked(row, reason))
                                .unwrap_or_default()
                        }
                        _ if r.kind == stagecoach_types::OutboxKind::Draft => {
                            blocked(row, format!("the draft {} could not be deleted", r.id))
                        }
                        _ => blocked(row, format!("the send {} could not be discarded", r.id)),
                    },
                }
            }
        };
        if !step.is_empty() {
            if !resilient {
                // The terminal undo reports the one item it halted at and leaves the rest.
                notes.push(
                    step.into_iter()
                        .next()
                        .map(|b| b.reason)
                        .unwrap_or_default(),
                );
                break;
            }
            for item in step {
                unsettled.insert(item.subject);
                notes.push(item.reason);
            }
        }
        index += advance;
    }
    Ok(Walk {
        blocked: notes,
        irreversible,
    })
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
            let blocked = undo_move(mail, store, folders, &m, ctx)?.err();
            Ok(SingleOutcome {
                set_id: source_set,
                walk: Walk {
                    blocked: blocked.into_iter().collect(),
                    irreversible,
                },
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
                walk: Walk {
                    blocked: stop.into_iter().collect(),
                    irreversible,
                },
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
                    blocked: res.err().into_iter().collect(),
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
