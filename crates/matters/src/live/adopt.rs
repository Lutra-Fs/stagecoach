use super::*;

impl Session<'_> {
    pub(super) fn verified_create(&self, uid: &str) -> Option<&CalendarChange> {
        self.creates.iter().rev().find(|change| {
            change.undone_by.is_none()
                && history::applied(change).is_some_and(|event| event.uid == uid)
        })
    }

    pub(super) fn parent_record(&self, todo: &Event, receipt: &CalendarChange) -> Result<Record> {
        let source = receipt.matter_origin.as_ref();
        let original = parent_mail(&todo.uid, receipt);
        let mut parent_keys = source.map(|o| o.keys.clone()).unwrap_or_default();
        if parent_keys.is_empty() {
            if let Some(mid) = original.and_then(|s| crate::keys::message_id_str(s)) {
                parent_keys.push(MatterKey {
                    kind: KeyKind::Mid,
                    value: mid.into(),
                });
            }
        }
        let proposed = receipt
            .proposed
            .as_ref()
            .ok_or("missing verified create proposal")?;
        let mut record = new_record(todo.clone(), self.roles[&todo.calendar], parent_keys);
        record.cache.owner_due = source.is_none() || proposed.event.due != todo.due;
        record.cache.owner_description =
            source.is_none() || proposed.event.description != todo.description;
        Ok(record)
    }

    pub(super) fn adopt(
        &self,
        todo: &Event,
        receipt: &CalendarChange,
        message: &Message,
        verdict: &Verdict,
        context: &Context,
    ) -> Result<(Record, Decision)> {
        let record = self.parent_record(todo, receipt)?;
        let original = parent_mail(&todo.uid, receipt);
        let mut decision = decide(
            std::slice::from_ref(&record.matter),
            message,
            verdict,
            context,
        );
        // The original message only establishes the link to its existing phone state.
        if original == Some(message.envelope.key.0.as_str()) {
            if let stagecoach_types::VerdictBody::Judged {
                kind, next_step, ..
            } = &verdict.body
            {
                decision = Decision::Link(crate::Link {
                    uid: record.matter.uid.clone(),
                    new_keys: crate::keys(message, verdict)
                        .into_iter()
                        .filter(|key| !record.matter.keys.contains(key))
                        .collect(),
                    mail: crate::linked_mail(message, *kind, next_step),
                    changes: Default::default(),
                });
            }
        }
        Ok((record, decision))
    }
}

fn parent_mail<'a>(uid: &'a str, receipt: &'a CalendarChange) -> Option<&'a str> {
    receipt
        .matter_origin
        .as_ref()
        .map(|o| o.mail.0.as_str())
        .or_else(|| uid.strip_prefix("stagecoach-mail-"))
        .or_else(|| uid.strip_prefix("stagecoach-matter-"))
}

/// Initialize the binding and cached fields of an observed current to-do.
pub fn new_record(todo: Event, kind: MatterKind, keys: Vec<MatterKey>) -> Record {
    Record {
        matter: Matter {
            uid: todo.uid.clone(),
            title: todo.title.clone(),
            kind,
            state: if todo.status.as_deref() == Some("COMPLETED") {
                State::Done
            } else {
                State::Open
            },
            keys,
            mails: vec![],
        },
        calendar: todo.calendar.clone(),
        cache: Cache {
            todo: Some(todo),
            ..Default::default()
        },
        question: None,
        mem_pointer: None,
    }
}
