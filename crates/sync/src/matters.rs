use crate::run::Report;
use stagecoach_matters::live::{IntakeError, IntakeOutcome};
use stagecoach_types::{
    calendar::{CalendarBackend, CalendarError, CalendarMutation},
    Location, MailBackend, MailKey, Store, ARCHIVE, INBOX, TRASH,
};
use std::collections::{HashMap, HashSet};

// Index monitored destinations once per pass for all linked messages.
struct MailLocations<'a> {
    backend: &'a dyn MailBackend,
    inbox: &'a HashSet<MailKey>,
    folders: Vec<&'a str>,
    pages: HashMap<String, Result<HashMap<MailKey, Option<Location>>, String>>,
}
impl MailLocations<'_> {
    fn outside_inbox(&mut self, key: &MailKey) -> Result<Option<Location>, String> {
        // A restore can postdate the original census. Refresh Inbox once on misses.
        for folder in self.folders.iter().copied().chain(std::iter::once(INBOX)) {
            let page = self.pages.entry(folder.into()).or_insert_with(|| {
                self.backend
                    .list(folder, usize::MAX)
                    .map(|rows| {
                        let mut by_key = HashMap::new();
                        for e in rows {
                            by_key
                                .entry(e.key)
                                .and_modify(|at| *at = None)
                                .or_insert(Some(e.at));
                        }
                        by_key
                    })
                    .map_err(|e| e.to_string())
            });
            if let Some(at) = page.as_ref().map_err(Clone::clone)?.get(key) {
                return at
                    .clone()
                    .map(Some)
                    .ok_or_else(|| "multiple messages have this MailKey".into());
            }
        }
        let mut checked = self.folders.clone();
        checked.push(INBOX);
        stagecoach_matters::live::other_folder(self.backend, key, &checked)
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
                && found
                    .source
                    .as_deref()
                    .is_some_and(|raw| stagecoach_caldav::source::equivalent(raw, &proposed.source))
        }),
        Err(_) => false,
    })
}

/// Configuration shared by the matter census and incoming mail processing.
pub struct Config<'a> {
    pub lists: Option<stagecoach_matters::live::ListScope<'a>>,
    pub event_calendar: Option<&'a str>,
    pub zone: &'a str,
    pub owners: &'a [String],
    pub mem: &'a stagecoach_matters::mem::Config,
}

/// Apply the published inputs in dedicated matter and event change sets.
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
        event_calendar,
        zone,
        owners,
        mem,
    } = config;
    let matter_set = report.matter_set.as_deref();
    let event_set = report.event_set.as_deref().or(matter_set);
    if lists.is_some() && matter_set.is_none() {
        return Err("missing matter change set".into());
    }
    if event_calendar.is_some() && event_set.is_none() {
        return Err("missing event change set".into());
    }
    let headers = lists.map(|_| stagecoach_matters::live::read_sent(store, mail, dry));
    let mut session = lists
        .map(|lists| {
            stagecoach_matters::live::Session::open(
                calendar,
                store,
                lists,
                matter_set.expect("checked matter_set"),
                dry,
            )
        })
        .transpose()?;
    let event_lock = if let Some(session) = &mut session {
        report.matter_plan.append(&mut session.plan);
        None
    } else {
        Some(stagecoach_types::OpLockGuard::acquire(store).map_err(|e| e.to_string())?)
    };
    let mut replaced = HashSet::new();
    let mut previews = Vec::new();
    for (message, verdict) in report.preview_mails.drain(..).rev() {
        if replaced.insert(verdict.key.clone())
            && matches!(verdict.body, stagecoach_types::VerdictBody::Judged { .. })
        {
            previews.push(Ok((message, verdict)));
        }
    }
    let pending = store
        .pending_matter_inputs()
        .map_err(|e| e.to_string())?
        .filter(|row| !row.as_ref().is_ok_and(|(_, v)| replaced.contains(&v.key)))
        .chain(previews.into_iter().rev());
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
                        !mail.is_trash(folder)
                            && ![INBOX, TRASH]
                                .iter()
                                .any(|s| folder.eq_ignore_ascii_case(s))
                    }),
            )
            .collect(),
    });
    let mut event_intake = event_calendar
        .map(|destination| crate::events::EventIntake::new(calendar, destination, zone, dry));
    for row in pending {
        let (mut message, verdict) = row.map_err(|e| e.to_string())?;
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
        let mut plan = Vec::new();
        let mut outcome = if let Some(session) = &mut session {
            let today = stagecoach_matters::local_day(verdict.at, zone)?;
            let intake = match report.preview_quotes_owner.remove(&verdict.key) {
                Some(quoted) => {
                    session.intake_with_quote(&message, &verdict, today, owners, quoted)
                }
                None => session.intake(&message, &verdict, today, owners),
            };
            let result = match intake {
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
            plan.append(&mut session.plan);
            result
        } else {
            IntakeOutcome::Applied
        };
        if let Some(intake) = &mut event_intake {
            let guard = session
                .as_ref()
                .map(|s| s.guard())
                .or(event_lock.as_ref())
                .expect("intake lock");
            if let Err(error) = intake.apply(
                guard,
                event_set.expect("checked event_set"),
                &verdict,
                &mut plan,
            ) {
                report
                    .errors
                    .push(format!("Defer events from {}: {error}", verdict.key.0));
                outcome = IntakeOutcome::Deferred;
            }
        }
        if let IntakeOutcome::Refused(reason) = &outcome {
            report.errors.push(reason.clone());
        }
        report.matter_plan.append(&mut plan);
        if !dry && outcome == IntakeOutcome::Applied {
            store
                .finish_matter_mail(&message.envelope.key)
                .map_err(|e| e.to_string())?;
        }
    }
    let (Some(mut session), Some(headers)) = (session, headers) else {
        return Ok(());
    };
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
