use crate::run::Report;
use stagecoach_matters::live::{IntakeError, IntakeOutcome};
use stagecoach_types::{
    calendar::{CalendarBackend, CalendarError, CalendarMutation},
    MailBackend, MailKey, Store,
};

// Verify the receipt and check the external object before counting a deferred create.
fn create_not_visible(
    calendar: &dyn CalendarBackend,
    store: &dyn Store,
    key: &MailKey,
    id: i64,
) -> Result<bool, String> {
    let Some(change) = store.calendar_change(id).map_err(|e| e.to_string())? else {
        return Ok(false);
    };
    if change.operation != "create"
        || change.rejected
        || change.transfer_matter.is_some()
        || change
            .matter_origin
            .as_ref()
            .is_none_or(|origin| origin.mail != *key)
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
#[expect(
    clippy::too_many_arguments,
    reason = "Convenience entry accepts explicit borrowed dependencies and list configuration."
)]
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

#[expect(
    clippy::too_many_arguments,
    reason = "Single orchestration boundary consumes borrowed dependencies and list configuration without another wrapper."
)]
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
        if store.set_is_closed(owner).map_err(|e| e.to_string())? {
            if !dry {
                store
                    .finish_matter_mail(&message.envelope.key)
                    .map_err(|e| e.to_string())?;
            }
            continue;
        }
        session.select_set(owner, "cli", simulated.get(owner).copied().unwrap_or(0))?;
        let today = stagecoach_matters::local_day(verdict.at, zone)?;
        let outcome = match session.intake(&message, &verdict, today, owners) {
            Ok(outcome) => outcome,
            Err(error) => {
                let deferred = match &error {
                    IntakeError::Calendar(CalendarError::Unverified { receipt_id, .. }) => {
                        create_not_visible(calendar, store, &message.envelope.key, *receipt_id)?
                    }
                    _ => false,
                };
                if deferred {
                    report.deferred_todo_creates += 1;
                } else {
                    report.errors.push(error.to_string());
                }
                session
                    .plan
                    .push(format!("Defer {}: {error}", message.envelope.key.0));
                IntakeOutcome::Deferred
            }
        };
        if let IntakeOutcome::Refused(reason) = &outcome {
            report.errors.push(reason.clone());
        }
        if owner != set {
            for line in &mut session.plan {
                *line = format!("[{owner}] {line}");
            }
        }
        report.matter_plan.append(&mut session.plan);
        if dry {
            simulated.insert(owner.to_owned(), session.used());
        } else if outcome == IntakeOutcome::Applied {
            store
                .finish_matter_mail(&message.envelope.key)
                .map_err(|e| e.to_string())?;
        } else if outcome == IntakeOutcome::Capacity {
            store
                .handoff_matter_mail(&message.envelope.key)
                .map_err(|e| e.to_string())?;
        }
    }
    session.select_set(set, "cli", simulated.get(set).copied().unwrap_or(0))?;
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
