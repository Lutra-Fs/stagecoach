//! Write independent private event candidates under the mail intake lock.
use stagecoach_journal::calendar::{execute_locked, preview_locked, Write, WriteIntent};
use stagecoach_matters::live::{resolve_list, IntakeOutcome};
use stagecoach_types::{calendar::*, OpLockGuard, Verdict, VerdictBody};
use std::collections::HashSet;

pub struct EventIntake<'a> {
    backend: &'a dyn CalendarBackend,
    destination: &'a str,
    zone: &'a str,
    dry: bool,
    target: Option<String>,
    existing_uids: Option<HashSet<String>>,
}
impl<'a> EventIntake<'a> {
    pub fn new(
        backend: &'a dyn CalendarBackend,
        destination: &'a str,
        zone: &'a str,
        dry: bool,
    ) -> Self {
        Self {
            backend,
            destination,
            zone,
            dry,
            target: None,
            existing_uids: None,
        }
    }
    // A verified previous create (including an undone one) satisfies this
    // automatic input. For delayed writes, verify the exact original proposal
    // before finishing intake so undo always has a conditional revision.
    fn already_recorded(
        &self,
        guard: &OpLockGuard<'_>,
        calendar: &str,
        uid: &str,
    ) -> Result<bool, String> {
        let Some(mut receipt) = guard
            .latest_calendar_create(calendar, uid)
            .map_err(|e| e.to_string())?
        else {
            return Ok(false);
        };
        let id = match &receipt.mutation {
            Some(CalendarMutation::Applied { .. }) => return Ok(true),
            Some(CalendarMutation::Queued { object_id })
            | Some(CalendarMutation::Unconfirmed {
                object_id: Some(object_id),
            }) => object_id,
            _ => return Err(receipt.unverified_error().to_string()),
        };
        let object = self
            .backend
            .get_object(calendar, id)
            .map_err(|_| receipt.unverified_error().to_string())?;
        let event = stagecoach_caldav::writable_event(object, false).map_err(|e| e.to_string())?;
        if !stagecoach_journal::calendar::reconcile_proposal(&mut receipt, &event, false) {
            return Err(receipt.unverified_error().to_string());
        }
        if !self.dry {
            guard
                .confirm_matter_step(&receipt)
                .map_err(|e| e.to_string())?;
        }
        Ok(true)
    }
    pub fn apply(
        &mut self,
        guard: &OpLockGuard<'_>,
        set: &str,
        verdict: &Verdict,
        plan: &mut Vec<String>,
    ) -> Result<IntakeOutcome, String> {
        let VerdictBody::Judged { events, .. } = &verdict.body else {
            return Ok(IntakeOutcome::Applied);
        };
        if events.is_empty() {
            return Ok(IntakeOutcome::Applied);
        }
        for (idx, candidate) in events.iter().enumerate() {
            let key = &verdict.key.0;
            let times = candidate.times();
            // The same verdict already recorded these candidates for review when it was published.
            let review = candidate
                .review_reason()
                .or_else(|| times.is_none().then_some("missing or invalid time range"));
            if let Some(reason) =
                review.or_else(|| times.is_none().then_some("missing or invalid time range"))
            {
                plan.push(format!(
                    "Review mail {key} event {} ({reason}): {}",
                    idx + 1,
                    candidate.title
                ));
                continue;
            }
            let (start, end) = times.expect("validated event times");
            if self.target.is_none() {
                let calendars = self.backend.calendars().map_err(|e| e.to_string())?;
                let id = resolve_list(&calendars, self.destination)?;
                if !calendars
                    .iter()
                    .any(|c| c.id == id && c.accepts(Component::Event))
                {
                    return Err("configured event calendar does not accept VEVENT".into());
                }
                self.target = Some(id);
            }
            let calendar = self.target.as_ref().unwrap().clone();
            let uid = if idx == 0 {
                format!("stagecoach-mail-event-{key}")
            } else {
                format!("stagecoach-mail-event-{key}-{idx}")
            };
            if self.already_recorded(guard, &calendar, &uid)? {
                continue;
            }
            if events.len() > 4 && self.existing_uids.is_none() {
                let uids = self
                    .backend
                    .event_uids(&calendar)
                    .map_err(|e| e.to_string())?;
                self.existing_uids = Some(uids);
            }
            if match &self.existing_uids {
                Some(uids) => uids.contains(&uid),
                None => self
                    .backend
                    .has_event_uid(&calendar, &uid)
                    .map_err(|e| e.to_string())?,
            } {
                continue;
            }
            let event = Event {
                uid: uid.clone(),
                id: String::new(),
                calendar,
                component: Component::Event,
                title: candidate.title.clone(),
                start: Some(start),
                end: Some(end),
                timezone: Some(self.zone.into()),
                location: candidate.location.clone(),
                description: Some(format!("Source mail: {key}")),
                busy: true,
                attendees: vec![],
                organizer: None,
                recurring: false,
                recurrence: None,
                recurrence_id: None,
                sequence: 0,
                status: None,
                transparency: None,
                due: None,
                completed: None,
                priority: None,
                revision: None,
                source: None,
            };
            let write = Write::Create(event);
            if self.dry {
                preview_locked(self.backend, guard, write).map_err(|e| e.to_string())?;
            } else {
                let receipt = execute_locked(
                    self.backend,
                    guard,
                    write,
                    WriteIntent::Direct { set_id: Some(set) },
                )
                .map_err(|e| e.to_string())?;
                if !matches!(receipt.mutation, Some(CalendarMutation::Applied { .. })) {
                    return Err(receipt.unverified_error().to_string());
                }
                if let Some(existing) = &mut self.existing_uids {
                    existing.insert(uid);
                }
            }
            plan.push(format!(
                "Create private event from mail {key}: {}",
                candidate.title
            ));
        }
        Ok(IntakeOutcome::Applied)
    }
}
