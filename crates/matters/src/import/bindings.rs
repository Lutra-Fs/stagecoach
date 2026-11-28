use super::source::LegacyEvent;
use stagecoach_types::{calendar::Event, matter::*, MailKey};
use std::collections::{HashMap, HashSet};

// Includes claims made earlier in this import, even during preview.
pub(super) struct Bindings {
    existing: HashMap<String, Record>,
    stable_ids: HashSet<String>,
    keys: HashMap<MatterKey, String>,
    mails: HashMap<MailKey, String>,
}

impl Bindings {
    pub fn new(records: Vec<Record>) -> Self {
        let mut existing = HashMap::new();
        let mut stable_ids = HashSet::new();
        let mut keys = HashMap::new();
        let mut mails = HashMap::new();
        for record in records {
            let owner = &record.matter.uid;
            stable_ids.insert(owner.clone());
            keys.extend(
                record
                    .matter
                    .keys
                    .iter()
                    .cloned()
                    .map(|key| (key, owner.clone())),
            );
            mails.extend(
                record
                    .matter
                    .mails
                    .iter()
                    .map(|mail| (mail.key.clone(), owner.clone())),
            );
            existing.insert(record.todo_uid().to_owned(), record);
        }

        Self {
            existing,
            stable_ids,
            keys,
            mails,
        }
    }

    pub fn record(&mut self, todo: &Event, role: MatterKind) -> Result<Record, String> {
        let uid = &todo.uid;
        let mut record = if let Some(current) = self.existing.remove(uid) {
            if current.cache.todo.is_some() && !current.same_step(todo, role) {
                return Err(format!(
                    "to-do {uid} changed; sync the existing matter and repeat import"
                ));
            }
            current
        } else if self.stable_ids.contains(uid) {
            return Err(format!("matter {uid} is bound to a different to-do"));
        } else {
            let mut new = crate::live::new_record(todo.clone(), role, Vec::new());
            new.cache.owner_description = todo.description.is_some();
            new.cache.owner_due = todo.due.is_some();
            new
        };
        record.matter.kind = role;
        record.matter.title = todo.title.clone();
        record.matter.state = match todo.status.as_deref() {
            Some("COMPLETED") => State::Done,
            Some("CANCELLED") => State::Cancelled,
            _ => State::Open,
        };
        record.calendar = todo.calendar.clone();
        record.cache.todo = Some(todo.clone());
        record.cache.source = todo.source.clone();
        Ok(record)
    }

    pub fn merge(
        &mut self,
        record: &mut Record,
        event: LegacyEvent,
        mut notice: impl FnMut(String),
    ) {
        // A correction based on the previous snapshot must preserve the imported links.
        record.cache.version = format!("import:{}", event.id);
        let owner = &record.matter.uid;
        for key in event.keys {
            if let Some(other) = self.keys.get(&key) {
                if other != owner {
                    notice(format!("key {key} already belongs to {other}"));
                }
            } else {
                self.keys.insert(key.clone(), owner.clone());
                record.matter.keys.push(key);
            }
        }
        if record.mem_pointer.is_some()
            && event.mem_ref.is_some()
            && record.mem_pointer != event.mem_ref
        {
            notice(format!("kept the existing Mem pointer on {owner}"));
        }
        record.mem_pointer = record.mem_pointer.take().or(event.mem_ref);
        if let Some(text) = event.question {
            if !is_turn_change_question(&text)
                || record.matter.kind != MatterKind::UserAction
                || record.matter.state != State::Open
            {
                notice(format!("legacy question for owner review: {text}"));
            } else if let Some(current) = &record.question {
                if current.text != text {
                    notice(format!(
                        "kept the existing question on {owner}; legacy question: {text}"
                    ));
                }
            } else {
                record.question = Some(Question {
                    id: format!("import:{}", event.id),
                    text,
                    answers: vec![Answer::Wait, Answer::KeepOpen],
                });
            }
        }
        for mail in event.mails {
            if let Some(owner) = self.mails.get(&mail.key) {
                notice(format!("mail {} already linked to {owner}", mail.key.0));
                continue;
            }
            self.mails.insert(mail.key.clone(), owner.clone());
            record.cache.mails.push(MailRef {
                key: mail.key.0.clone(),
                folder: None,
                sender: String::new(),
                subject: String::new(),
            });
            record.matter.mails.push(mail);
        }
    }
}

fn is_turn_change_question(text: &str) -> bool {
    [
        "这一步做完了吗？做完了我就改成等对方回复。",
        "这一步已经做完了吗？做完了我就改成等对方回复。",
        "这一步已经做完了吗？做完了我就改成等回复。",
    ]
    .iter()
    .any(|ending| text.ends_with(ending))
}
