use crate::run::Report;
use stagecoach_types::{
    calendar::{CalendarBackend, CalendarError, CalendarMutation},
    MailBackend, MailKey, Store,
};

// Intake returns its receipt reference as text. Verify the reference against the
// journal, then distinguish a missing object from a present but mismatched one.
fn create_not_visible(
    calendar: &dyn CalendarBackend,
    store: &dyn Store,
    key: &MailKey,
    error: &str,
) -> Result<bool, String> {
    let Some(id) = error
        .rsplit_once("; inspect receipt ")
        .and_then(|(_, id)| id.parse().ok())
    else {
        return Ok(false);
    };
    let Some(change) = store.calendar_change(id).map_err(|e| e.to_string())? else {
        return Ok(false);
    };
    if change.operation != "create"
        || change.rejected
        || change.transfer_matter.is_some()
        || !change
            .matter_origin
            .as_ref()
            .is_some_and(|origin| origin.mail == *key)
        || change.unverified_error().to_string() != error
    {
        return Ok(false);
    }
    let object = match &change.mutation {
        Some(
            CalendarMutation::Unconfirmed {
                object_id: Some(id),
            }
            | CalendarMutation::Queued { object_id: id },
        ) => id,
        _ => return Ok(false),
    };
    // Not visible yet, or visible now with exactly what was written: the next census
    // claims it. Anything else is a real mismatch.
    Ok(match calendar.get_object(&change.calendar, object) {
        Err(CalendarError::NotFound(_)) => true,
        Ok(found) => change.proposed.as_ref().is_some_and(|proposed| {
            found.events.iter().any(|e| e.uid == proposed.event.uid)
                && found.source.as_deref().is_some_and(|raw| {
                    stagecoach_calendula::source::equivalent(raw, &proposed.source)
                })
        }),
        Err(_) => false,
    })
}

/// Apply the published inputs in a dedicated matter change set.
pub fn apply(
    calendar: &dyn CalendarBackend,
    store: &dyn Store,
    mail: &dyn MailBackend,
    action: &str,
    waiting: &str,
    zone: &str,
    owners: &[String],
    mem: &stagecoach_matters::mem::Config,
    dry: bool,
    report: &mut Report,
) -> Result<(), String> {
    apply_groups(
        calendar,
        store,
        mail,
        action,
        waiting,
        &Default::default(),
        zone,
        owners,
        mem,
        dry,
        report,
    )
}

pub fn apply_groups(
    calendar: &dyn CalendarBackend,
    store: &dyn Store,
    mail: &dyn MailBackend,
    action: &str,
    waiting: &str,
    groups: &stagecoach_matters::live::ListGroups,
    zone: &str,
    owners: &[String],
    mem: &stagecoach_matters::mem::Config,
    dry: bool,
    report: &mut Report,
) -> Result<(), String> {
    let set = report
        .matter_set
        .as_deref()
        .ok_or("missing matter change set")?;
    let headers = stagecoach_matters::live::read_sent(store, mail, dry);
    let mut session = stagecoach_matters::live::Session::open_groups(
        calendar, store, action, waiting, groups, set, dry,
    )?;
    report.matter_plan.append(&mut session.plan);
    let mut pending = store.matter_inputs().map_err(|e| e.to_string())?;
    for (message, verdict) in report.preview_mails.drain(..) {
        pending.retain(|(_, old, _)| old.key != verdict.key);
        if matches!(verdict.body, stagecoach_types::VerdictBody::Judged { .. }) {
            pending.push((message, verdict, Some(set.to_owned())));
        }
    }
    let mut simulated = std::collections::HashMap::new();
    for (message, verdict, owner) in pending {
        let owner = owner.as_deref().unwrap_or(set);
        if store
            .outbox(&format!("set-{owner}"))
            .map_err(|e| e.to_string())?
            .is_some()
        {
            if !dry {
                store
                    .finish_matter_mail(&message.envelope.key)
                    .map_err(|e| e.to_string())?;
            }
            continue;
        }
        // Round-two pending rows named the automatic mail set. New matter receipts
        // belong to the consuming matter set when the original run predates separation.
        let owner = if owner.starts_with("local-") {
            set
        } else {
            owner
        };
        session.select_set(owner, simulated.get(owner).copied().unwrap_or(0))?;
        let today = stagecoach_matters::local_day(verdict.at, zone)?;
        let applied = match session.intake(&message, &verdict, today, owners) {
            Ok(applied) => {
                // Session also returns false for normal capacity and ownership deferrals.
                // Only a journal refusal carries this per-message diagnostic.
                if !applied {
                    let prefix = format!("Defer {}: ", message.envelope.key.0);
                    if let Some(reason) = session
                        .plan
                        .last()
                        .and_then(|line| line.strip_prefix(&prefix))
                    {
                        report.errors.push(reason.to_owned());
                    }
                }
                applied
            }
            Err(error) => {
                if create_not_visible(calendar, store, &message.envelope.key, &error)? {
                    report.deferred_todo_creates += 1;
                } else {
                    report.errors.push(error.clone());
                }
                session
                    .plan
                    .push(format!("Defer {}: {error}", message.envelope.key.0));
                false
            }
        };
        if owner != set {
            for line in &mut session.plan {
                *line = format!("[{owner}] {line}");
            }
        }
        report.matter_plan.append(&mut session.plan);
        if dry {
            simulated.insert(owner.to_owned(), session.used());
        } else if applied {
            store
                .finish_matter_mail(&message.envelope.key)
                .map_err(|e| e.to_string())?;
        } else if session.capacity_deferred() {
            store
                .handoff_matter_mail(&message.envelope.key)
                .map_err(|e| e.to_string())?;
        }
    }
    session.select_set(set, simulated.get(set).copied().unwrap_or(0))?;
    let sent = headers.and_then(|(h, unreadable)| {
        if unreadable > 0 {
            report.matter_plan.push(format!(
                "Retry {unreadable} unreadable Sent messages next sync"
            ));
        }
        session.apply_sent(h)
    });
    report.matter_plan.append(&mut session.plan);
    let memories = session.memories(mem);
    sent.and(memories)
}
