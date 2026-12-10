use crate::run::Report;
use stagecoach_matters::live::{IntakeError, IntakeOutcome};
use stagecoach_types::{
    calendar::{CalendarBackend, CalendarError, CalendarMutation},
    Location, MailBackend, MailKey, Store, ARCHIVE, INBOX, TRASH,
};
use std::collections::{HashMap, HashSet};

// Himalaya scans an entire folder to find a key. Index each needed folder once per pass.
struct MailLocations<'a> {
    backend: &'a dyn MailBackend,
    inbox: &'a HashSet<MailKey>,
    folders: Vec<&'a str>,
    pages: HashMap<String, Result<HashMap<MailKey, Location>, String>>,
}
impl MailLocations<'_> {
    fn outside_inbox(&mut self, key: &MailKey) -> Result<Option<Location>, String> {
        for folder in self.folders.iter().copied() {
            let page = self.pages.entry(folder.into()).or_insert_with(|| {
                self.backend
                    .list(folder, usize::MAX)
                    .map(|rows| rows.into_iter().map(|e| (e.key, e.at)).collect())
                    .map_err(|e| e.to_string())
            });
            if let Some(at) = page.as_ref().map_err(Clone::clone)?.get(key) {
                return Ok(Some(at.clone()));
            }
        }
        // A concurrent restore or move back to Inbox can postdate the original census.
        self.backend.find(INBOX, key).map_err(|e| e.to_string())
    }
}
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

/// Configuration shared by the matter census and incoming mail processing.
pub struct Config<'a> {
    pub lists: stagecoach_matters::live::ListScope<'a>,
    pub zone: &'a str,
    pub owners: &'a [String],
    pub mem: &'a stagecoach_matters::mem::Config,
}

/// Apply the published inputs in a dedicated matter change set.
pub fn apply(
    calendar: &dyn CalendarBackend,
    store: &dyn Store,
    mail: &dyn MailBackend,
    config: Config<'_>,
    dry: bool,
    report: &mut Report,
) -> Result<(), String> {
    let Config {
        lists,
        zone,
        owners,
        mem,
    } = config;
    let set = report
        .matter_set
        .as_deref()
        .ok_or("missing matter change set")?;
    let headers = stagecoach_matters::live::read_sent(store, mail, dry);
    let mut session = stagecoach_matters::live::Session::open(calendar, store, lists, set, dry)?;
    report.matter_plan.append(&mut session.plan);
    let mut pending = store.matter_inputs().map_err(|e| e.to_string())?;
    for (message, verdict) in report.preview_mails.drain(..) {
        pending.retain(|(_, old, _)| old.key != verdict.key);
        if matches!(verdict.body, stagecoach_types::VerdictBody::Judged { .. }) {
            pending.push((message, verdict, Some(set.to_owned())));
        }
    }
    let mut locations = report.matter_inbox.as_ref().map(|inbox| MailLocations {
        backend: mail,
        inbox,
        pages: HashMap::new(),
        folders: std::iter::once(ARCHIVE)
            .chain(
                report
                    .matter_folders
                    .iter()
                    .map(String::as_str)
                    .filter(|folder| {
                        ![INBOX, TRASH]
                            .iter()
                            .any(|s| folder.eq_ignore_ascii_case(s))
                    }),
            )
            .collect(),
    });
    let mut simulated = HashMap::new();
    for (mut message, verdict, owner) in pending {
        let owner = owner.as_deref().unwrap_or(set);
        if store.set_is_closed(owner).map_err(|e| e.to_string())? {
            if !dry {
                store
                    .finish_matter_mail(&message.envelope.key)
                    .map_err(|e| e.to_string())?;
            }
            continue;
        }
        if report.matter_inbox.is_none() && report.service_failure.is_some() {
            report
                .matter_plan
                .push(format!("Defer {} until Inbox can be read", verdict.key.0));
            continue;
        }
        if let Some(locations) = locations
            .as_mut()
            .filter(|l| !l.inbox.contains(&verdict.key))
        {
            match locations.outside_inbox(&verdict.key) {
                Ok(Some(at)) => message.envelope.at = at,
                Ok(None) => {
                    report.matter_plan.push(format!(
                        "Drop queued mail {}: absent from Inbox, Archive and configured folders",
                        verdict.key.0
                    ));
                    if !dry {
                        store
                            .finish_matter_mail(&verdict.key)
                            .map_err(|e| e.to_string())?;
                    }
                    continue;
                }
                Err(error) => {
                    report.matter_plan.push(format!(
                        "Defer {}: mailbox lookup failed: {error}",
                        verdict.key.0
                    ));
                    continue;
                }
            }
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
    if let Some(mut locations) = locations {
        let reconciled = session.reconcile_mail_locations(|key| {
            if locations.inbox.contains(key) {
                Ok(Some(INBOX.to_owned()))
            } else {
                locations.outside_inbox(key).map(|at| at.map(|a| a.folder))
            }
        });
        report.matter_plan.append(&mut session.plan);
        reconciled?;
    }
    let memories = session.memories(mem);
    sent.and(memories)
}
