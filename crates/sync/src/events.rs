//! Write independent private event candidates under the mail intake lock.
use stagecoach_journal::calendar::{execute_locked, preview_locked, Write, WriteIntent};
use stagecoach_matters::live::{resolve_list, IntakeOutcome};
use stagecoach_types::{calendar::*, EventChangeKind, OpLockGuard, Verdict, VerdictBody};

pub(crate) struct EventIntake<'a> {
    pub backend: &'a dyn CalendarBackend,
    pub guard: &'a OpLockGuard<'a>,
    pub destination: &'a str,
    pub zone: &'a str,
    pub set: &'a str,
    pub dry: bool,
}
impl EventIntake<'_> {
    // A verified previous create (including an undone one) satisfies this
    // automatic input. For delayed writes, verify the exact original proposal
    // before finishing intake so undo always has a conditional revision.
    fn already_recorded(&self, calendar: &str, uid: &str) -> Result<bool, String> {
        let changes = self.guard.calendar_changes().map_err(|e| e.to_string())?;
        let Some(mut receipt) = changes.into_iter().rev().find(|r| {
            r.operation == "create"
                && !r.rejected
                && r.calendar == calendar
                && r.proposed.as_ref().is_some_and(|p| p.event.uid == uid)
        }) else {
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
        let event =
            stagecoach_calendula::writable_event(object, false).map_err(|e| e.to_string())?;
        if !stagecoach_journal::calendar::reconcile_proposal(&mut receipt, &event, false) {
            return Err(receipt.unverified_error().to_string());
        }
        if !self.dry {
            self.guard
                .confirm_matter_step(&receipt)
                .map_err(|e| e.to_string())?;
        }
        Ok(true)
    }
    pub fn apply(
        &self,
        verdict: &Verdict,
        used: &mut usize,
        plan: &mut Vec<String>,
    ) -> Result<IntakeOutcome, String> {
        let VerdictBody::Judged { events, .. } = &verdict.body else {
            return Ok(IntakeOutcome::Applied);
        };
        if events.is_empty() {
            return Ok(IntakeOutcome::Applied);
        }
        let mut target = None;
        for (idx, candidate) in events.iter().enumerate() {
            let key = &verdict.key.0;
            let review = if !candidate.confirmed {
                Some("unconfirmed")
            } else if candidate.has_attendees {
                Some("attendees")
            } else {
                match candidate.change_kind {
                    EventChangeKind::Reschedule => Some("reschedule"),
                    EventChangeKind::Cancel => Some("cancellation"),
                    EventChangeKind::Create => None,
                }
            };
            let times = candidate.times();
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
            if target.is_none() {
                let calendars = self.backend.calendars().map_err(|e| e.to_string())?;
                let id = resolve_list(&calendars, self.destination)?;
                if !calendars
                    .iter()
                    .any(|c| c.id == id && c.accepts(Component::Event))
                {
                    return Err("configured event calendar does not accept VEVENT".into());
                }
                target = Some(id);
            }
            let calendar = target.as_ref().unwrap();
            let uid = if idx == 0 {
                format!("stagecoach-mail-event-{key}")
            } else {
                format!("stagecoach-mail-event-{key}-{idx}")
            };
            if self.already_recorded(calendar, &uid)? {
                continue;
            }
            if self
                .backend
                .has_event_uid(calendar, &uid)
                .map_err(|e| e.to_string())?
            {
                continue;
            }
            let capacity = stagecoach_types::remaining_set_capacity(
                &self
                    .guard
                    .changes(Some(self.set), "cli")
                    .map_err(|e| e.to_string())?,
            );
            if capacity <= if self.dry { *used } else { 0 } {
                plan.push(format!(
                    "Defer mail {key} event {}: change set full",
                    idx + 1
                ));
                return Ok(IntakeOutcome::Capacity);
            }
            let event = Event {
                uid,
                id: String::new(),
                calendar: calendar.clone(),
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
                preview_locked(self.backend, self.guard, write).map_err(|e| e.to_string())?;
                *used += 1;
            } else {
                let receipt = execute_locked(
                    self.backend,
                    self.guard,
                    write,
                    WriteIntent::Direct {
                        set_id: Some(self.set),
                    },
                )
                .map_err(|e| e.to_string())?;
                if !matches!(receipt.mutation, Some(CalendarMutation::Applied { .. })) {
                    return Err(receipt.unverified_error().to_string());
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
