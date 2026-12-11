use super::*;

/// The disposition of one published mail. Only a capacity deferral changes its owning set.
#[derive(Debug, PartialEq, Eq)]
pub enum IntakeOutcome {
    Applied,
    Deferred,
    Capacity,
    Refused(String),
}

#[derive(Debug, thiserror::Error)]
pub enum IntakeError {
    #[error("{0}")]
    Matter(String),
    #[error(transparent)]
    Calendar(#[from] CalendarError),
}

fn time_text(time: &EventTime) -> &str {
    match time {
        EventTime::Date(s) | EventTime::DateTime(s) => s,
    }
}

impl Session<'_> {
    pub fn intake(
        &mut self,
        message: &Message,
        verdict: &Verdict,
        today: NaiveDate,
        owners: &[String],
    ) -> std::result::Result<IntakeOutcome, IntakeError> {
        self.intake_with_quote(
            message,
            verdict,
            today,
            owners,
            replies::quotes_owner(&message.body_text, owners),
        )
    }

    pub fn intake_with_quote(
        &mut self,
        message: &Message,
        verdict: &Verdict,
        today: NaiveDate,
        owners: &[String],
        quoted: bool,
    ) -> std::result::Result<IntakeOutcome, IntakeError> {
        self.intake_mail(
            message,
            verdict,
            today,
            quoted
                && !owners
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(&message.envelope.from_addr)),
            None,
            false,
        )
    }

    pub fn intake_with_due(
        &mut self,
        message: &Message,
        verdict: &Verdict,
        today: NaiveDate,
        owners: &[String],
        explicit_due: Option<EventTime>,
    ) -> std::result::Result<IntakeOutcome, IntakeError> {
        let quoted = !owners
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&message.envelope.from_addr))
            && replies::quotes_owner(&message.body_text, owners);
        self.intake_mail(message, verdict, today, quoted, explicit_due, true)
    }

    fn intake_mail(
        &mut self,
        message: &Message,
        verdict: &Verdict,
        today: NaiveDate,
        quotes_owner: bool,
        explicit_due: Option<EventTime>,
        deliberate: bool,
    ) -> std::result::Result<IntakeOutcome, IntakeError> {
        let models = self.models();
        let context = Context {
            today,
            quotes_owner,
            platform_mirror: message
                .list_id
                .as_deref()
                .is_some_and(|id| id.trim_end_matches('>').ends_with("github.com")),
        };

        let mut uid = format!("stagecoach-matter-{}", message.envelope.key.0);
        let mut identities = std::collections::BTreeSet::new();
        for key in std::iter::once(&message.envelope.key)
            .chain(&message.in_reply_to)
            .chain(&message.references)
        {
            for prefix in ["stagecoach-mail-", "stagecoach-matter-"] {
                identities.insert(format!("{prefix}{}", key.0.trim_matches(['<', '>'])));
            }
        }
        let keys = crate::keys(message, verdict);
        for receipt in self
            .creates
            .iter()
            .filter(|c| history::applied(c).is_some())
        {
            let Some(proposal) = &receipt.proposed else {
                continue;
            };
            let object = &proposal.event.uid;
            let origin = receipt.matter_origin.as_ref();
            let original_mail =
                origin.map_or_else(|| object == &uid, |o| o.mail == message.envelope.key);
            if receipt.undone_by.is_some() {
                if deliberate && original_mail {
                    uid = format!("stagecoach-matter-{}", id());
                }
                continue;
            }
            let related = origin.map_or_else(
                || identities.contains(object),
                |o| original_mail || o.keys.iter().any(|k| keys.contains(k)),
            );
            if context.platform_mirror || !related || self.records.contains_key(object) {
                continue;
            }
            if !self.unlinked.contains_key(object) {
                let (locations, complete) = self.outside.get_or_insert_with(|| {
                    outside_locations(self.backend, &self.calendars, &self.roles)
                });
                if let Some(list) = locations.get(object) {
                    self.plan.push(format!(
                        "Parent {object} is outside the configured lists ({list})"
                    ));
                    return Ok(IntakeOutcome::Deferred);
                }
                if !*complete || !self.census_complete {
                    self.plan.push(format!(
                        "Location unresolved for parent {object}; refresh the calendars"
                    ));
                    return Ok(IntakeOutcome::Deferred);
                }
                continue;
            }
            identities.insert(object.clone());
        }
        if !context.platform_mirror && identities.iter().any(|id| self.duplicates.contains(id)) {
            self.plan.push(format!(
                "Which copy of the to-do belongs to {}?",
                message.envelope.key.0
            ));
            return Ok(IntakeOutcome::Deferred);
        }
        let candidates: Vec<_> = identities
            .iter()
            .filter_map(|uid| self.unlinked.get(uid))
            .filter(|e| e.status.as_deref() != Some("CANCELLED"))
            .collect();
        let mut decision = decide(&models, message, verdict, &context);
        let mut matches = match &decision {
            Decision::Ambiguous(uids) => uids.clone(),
            Decision::Link(link)
            | Decision::Ask { link, .. }
            | Decision::ReopenThenLink { link, .. } => vec![link.uid.clone()],
            _ => vec![],
        };
        matches.extend(candidates.iter().map(|e| e.uid.clone()));
        if !context.platform_mirror && matches.len() > 1 {
            self.plan.push(format!(
                "Which to-do does {} belong to? {}",
                message.envelope.key.0,
                matches.join(", ")
            ));
            return Ok(IntakeOutcome::Deferred);
        }
        let mut existing = None;
        if let Some(todo) = candidates.first().copied().filter(|_| {
            !context.platform_mirror
                && !models
                    .iter()
                    .any(|m| m.mails.iter().any(|l| l.key == message.envelope.key))
        }) {
            let Some(receipt) = self.verified_create(&todo.uid) else {
                self.plan.push(format!(
                    "Which to-do belongs to {}? Inspect the origin of {}.",
                    message.envelope.key.0, todo.uid
                ));
                return Ok(IntakeOutcome::Deferred);
            };
            let (record, incoming) = self
                .adopt(todo, receipt, message, verdict, &context)
                .map_err(IntakeError::Matter)?;
            decision = incoming;
            existing = Some(record);
        }
        if matches!(decision, Decision::Create { .. }) && !self.census_complete {
            self.plan.push(format!(
                "Defer {} until the configured lists are readable",
                message.envelope.key.0
            ));
            return Ok(IntakeOutcome::Deferred);
        }

        let key = &message.envelope.key.0;
        let mut summary;
        let (mut record, mail, edit) = match decision {
            Decision::Nothing => {
                self.plan.push(format!("{key}: no change"));
                return Ok(IntakeOutcome::Applied);
            }
            Decision::Create {
                kind,
                title,
                description,
                due,
                mail,
                keys,
            } => {
                let calendar = self.list(kind);
                let due = explicit_due.or(due);
                let when = due.as_ref().map(time_text).unwrap_or("undated");
                summary = format!("{key}: create {title} in {calendar} ({when}) — {description}");
                let todo = mail_todo(uid, calendar, title, description, due);
                (
                    adopt::new_record(todo, kind, keys),
                    mail,
                    CalendarEdit::Create,
                )
            }
            other => {
                let (link, reopen, ask) = match other {
                    Decision::Link(l) => (l, false, None),
                    Decision::ReopenThenLink { link, question } => (link, true, question),
                    Decision::Ask { link, question } => (link, false, Some(question)),
                    _ => unreachable!(),
                };
                let reason = match (reopen, &ask, &existing) {
                    (true, _, _) => "reopen and link",
                    (_, Some(_), _) => "ask",
                    (_, _, Some(_)) => "link existing to-do",
                    _ => "link",
                };
                summary = format!("{key}: {reason} {}", link.uid);
                if self.unresolved.contains(&link.uid) {
                    self.plan
                        .push(format!("Defer {key} until the to-do is resolved"));
                    return Ok(IntakeOutcome::Deferred);
                }
                let mut r = existing
                    .clone()
                    .unwrap_or_else(|| self.records[&link.uid].clone());
                let old = r.cache.todo.as_ref().ok_or_else(|| {
                    IntakeError::Matter("matter has no to-do snapshot; refresh its calendar".into())
                })?;
                let mut todo = old.clone();
                if reopen {
                    todo.status = Some("NEEDS-ACTION".into());
                    todo.completed = None;
                }
                if let Some(kind) = link.changes.kind {
                    todo.calendar = self.list(kind);
                    summary.push_str(&format!(" → {}", todo.calendar));
                    r.matter.kind = kind;
                }
                if let Some(step) = link.changes.next_step.filter(|step| {
                    !r.cache.owner_description
                        && stagecoach_types::matter::reference::body(old.description.as_deref())
                            != Some(step.as_str())
                }) {
                    summary.push_str(&format!(" — {step}"));
                    todo.description = Some(step);
                }
                if let Some(due) = link
                    .changes
                    .due
                    .filter(|due| !r.cache.owner_due && old.due.as_ref() != Some(due))
                {
                    summary.push_str(&format!(" (due {})", time_text(&due)));
                    todo.due = Some(due);
                }
                let edit = if todo != *old {
                    let edit = CalendarEdit::Change(old.clone());
                    let updated =
                        proposed_update(old, todo, self.dry).map_err(IntakeError::Matter)?;
                    r.calendar = updated.calendar.clone();
                    r.cache.todo = Some(updated);
                    edit
                } else {
                    CalendarEdit::None
                };
                if reopen {
                    r.matter.state = State::Open;
                }
                if matches!(
                    verdict.body,
                    stagecoach_types::VerdictBody::Judged {
                        kind: stagecoach_types::Kind::UserAction,
                        ..
                    }
                ) && crate::latest_ask(&r.matter) <= link.mail.sent_at
                {
                    r.question = None;
                }
                if let Some(q) = ask {
                    summary.push_str(&format!(" — {q}"));
                    r.question = Some(QuestionKind::TurnChange.question(id(), q));
                }
                r.matter.keys.extend(link.new_keys);
                (r, link.mail, edit)
            }
        };
        if self.writes + edit.cost(&record) > self.limit {
            self.plan.push(format!(
                "Defer {key} until the next sync so this run stays undoable"
            ));
            return Ok(IntakeOutcome::Capacity);
        }
        if self.dry && matches!(edit, CalendarEdit::Create) {
            stagecoach_journal::calendar::check_pending_create(&self.creates, record.todo_uid())?;
        }
        attach(&mut record, message, mail);
        match self.journal(record, edit) {
            Ok(()) => {
                if let Some(parent) = existing {
                    self.unlinked.remove(parent.todo_uid());
                }
            }
            Err(error @ (CalendarError::Service(_) | CalendarError::Unverified { .. })) => {
                return Err(error.into());
            }
            Err(error) => {
                self.plan
                    .push(format!("Defer {}: {error}", message.envelope.key.0));
                return Ok(IntakeOutcome::Refused(error.to_string()));
            }
        }
        self.plan.push(summary);

        Ok(IntakeOutcome::Applied)
    }
}
