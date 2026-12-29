//! One snapshot of both lists under the same local operation lock as calendar writes.
use crate::{
    decide, replies, Context, Decision, KeyKind, LinkedMail, Matter, MatterIndex, MatterKey,
    MatterKind, State,
};
use chrono::NaiveDate;
use stagecoach_types::{
    calendar::*,
    matter::{Answer, Cache, MailRef, Outcome, QuestionKind, Record},
    MailBackend, MailKey, Message, OpLockGuard, Store, Verdict,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

mod adopt;
pub use adopt::new_record;
mod binding;
mod census;
pub use census::observe_delta;
mod completion;
pub use completion::completion_target;
mod correction;
pub use correction::{correct_run, correct_single};
mod edit;
mod history;
use history::History;
mod intake;
pub use intake::{IntakeError, IntakeOutcome};
mod lists;
mod mail_locations;
pub use lists::{mail_todo, resolve_list, ListGroups};
pub use lists::{outside_locations, ListedTodos};
pub use mail_locations::other_folder;
mod view;
pub use view::{calendar_projection, CalendarMatters};
mod sent;
pub use sent::read_sent;

type Result<T> = std::result::Result<T, String>;
pub const DELETED: &str = "The to-do was deleted: not doing it, or deleted by mistake?";
pub const REPLIED: &str = crate::REPLY_QUESTION;
fn id() -> String {
    format!("{:032x}", rand::random::<u128>())
}
fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}
#[expect(
    clippy::large_enum_variant,
    reason = "A short-lived decision owns its optional replacement; boxing adds allocation to the common write path."
)]
enum CalendarEdit {
    None,
    Create,
    Change(Event),
}

/// Configured list roles used by census and synchronization.
#[derive(Clone, Copy)]
pub struct ListScope<'a> {
    pub action: &'a str,
    pub waiting: &'a str,
    pub groups: &'a ListGroups,
}

#[derive(Default)]
struct CreatesIndex {
    active_by_origin_mail: HashMap<MailKey, Vec<usize>>,
    active_by_origin_key: HashMap<MatterKey, Vec<usize>>,
    active_legacy_by_uid: HashMap<String, Vec<usize>>,
    undone_by_origin_mail: HashSet<MailKey>,
    undone_legacy_uids: HashSet<String>,
    latest_verified_by_uid: HashMap<String, usize>,
}

impl CreatesIndex {
    fn build(creates: &[CalendarChange]) -> Self {
        let mut index = Self::default();
        for (idx, change) in creates.iter().enumerate() {
            let Some(applied_event) = history::applied(change) else {
                continue;
            };
            if change.undone_by.is_none() {
                index
                    .latest_verified_by_uid
                    .insert(applied_event.uid.clone(), idx);
            }
            let Some(proposal) = &change.proposed else {
                continue;
            };
            if change.undone_by.is_some() {
                match &change.matter_origin {
                    Some(origin) => {
                        index.undone_by_origin_mail.insert(origin.mail.clone());
                    }
                    None => {
                        index.undone_legacy_uids.insert(proposal.event.uid.clone());
                    }
                }
                continue;
            }
            match &change.matter_origin {
                Some(origin) => {
                    index
                        .active_by_origin_mail
                        .entry(origin.mail.clone())
                        .or_default()
                        .push(idx);
                    for key in &origin.keys {
                        index
                            .active_by_origin_key
                            .entry(key.clone())
                            .or_default()
                            .push(idx);
                    }
                }
                None => {
                    index
                        .active_legacy_by_uid
                        .entry(proposal.event.uid.clone())
                        .or_default()
                        .push(idx);
                }
            }
        }
        index
    }

    fn has_undone_origin(&self, mail: &MailKey, legacy_uid: &str) -> bool {
        self.undone_by_origin_mail.contains(mail) || self.undone_legacy_uids.contains(legacy_uid)
    }

    fn matching_active(
        &self,
        mail: &MailKey,
        keys: &[MatterKey],
        identities: &BTreeSet<String>,
    ) -> BTreeSet<usize> {
        let mut matched = BTreeSet::new();
        if let Some(indices) = self.active_by_origin_mail.get(mail) {
            matched.extend(indices.iter().copied());
        }
        for key in keys {
            if let Some(indices) = self.active_by_origin_key.get(key) {
                matched.extend(indices.iter().copied());
            }
        }
        for uid in identities {
            if let Some(indices) = self.active_legacy_by_uid.get(uid) {
                matched.extend(indices.iter().copied());
            }
        }
        matched
    }

    fn verified_create_index(&self, uid: &str) -> Option<usize> {
        self.latest_verified_by_uid.get(uid).copied()
    }
}

pub struct Session<'a> {
    backend: &'a dyn CalendarBackend,
    store: OpLockGuard<'a>,
    set: String,
    action: String,
    waiting: String,
    roles: BTreeMap<String, MatterKind>,
    dry: bool,
    records: BTreeMap<String, Record>,
    matter_index: MatterIndex,
    unlinked: BTreeMap<String, Event>,
    pub plan: Vec<String>,
    census_complete: bool,
    calendars: Vec<Calendar>,
    outside: Option<(BTreeMap<String, String>, bool)>,
    absent: std::collections::BTreeSet<String>,
    creates: Vec<CalendarChange>,
    creates_index: CreatesIndex,
    duplicates: std::collections::BTreeSet<String>,
    unresolved: std::collections::BTreeSet<String>,
}

impl<'a> Session<'a> {
    pub fn guard(&self) -> &OpLockGuard<'a> {
        &self.store
    }

    fn store_record(&mut self, record: Record) {
        let uid = record.matter.uid.clone();
        self.matter_index
            .replace(self.records.get(&uid).map(|r| &r.matter), &record.matter);
        self.records.insert(uid, record);
    }

    fn journal(
        &mut self,
        mut record: Record,
        edit: CalendarEdit,
    ) -> std::result::Result<(), CalendarError> {
        record.cache.version = id();
        if let Some(source) = record.cache.todo.as_ref().and_then(|e| e.source.as_ref()) {
            record.cache.source = Some(source.clone());
        }
        let uid = record.matter.uid.clone();
        if !self.dry {
            let steps = match edit {
                CalendarEdit::None => vec![],
                CalendarEdit::Create => self.apply_edit(&mut record, None)?,
                CalendarEdit::Change(old) => self.apply_edit(&mut record, Some(old))?,
            };
            edit::record_matter_locked(
                &self.store,
                &self.set,
                &record,
                self.records.get(&uid),
                steps,
            )?;
        }
        self.store_record(record);
        Ok(())
    }
    fn list(&self, kind: MatterKind) -> String {
        match kind {
            MatterKind::Waiting => self.waiting.clone(),
            MatterKind::UserAction => self.action.clone(),
        }
    }
    fn in_scope(&self, r: &Record) -> bool {
        self.roles.contains_key(&r.calendar)
    }
    pub fn apply_sent(&mut self, headers: Vec<Message>) -> Result<()> {
        let mut owners = BTreeMap::new();
        let mut linked = std::collections::BTreeSet::new();
        for record in self.records.values() {
            for key in record.matter.keys.iter().filter(|k| k.kind == KeyKind::Mid) {
                owners.insert(key.value.clone(), record.matter.uid.clone());
            }
            linked.extend(record.matter.mails.iter().map(|m| m.key.clone()));
        }
        for message in headers {
            let env = &message.envelope;
            let Some(mid) = crate::keys::message_id(&env.key) else {
                continue;
            };
            if linked.contains(&env.key) {
                continue;
            }
            let mut matches: std::collections::BTreeSet<_> = message
                .in_reply_to
                .iter()
                .chain(&message.references)
                .filter_map(crate::keys::message_id)
                .filter_map(|parent| owners.get(parent))
                .cloned()
                .collect();
            if !matches.is_empty() {
                matches.extend(owners.get(mid).cloned());
            }
            if matches.len() > 1 {
                self.plan.push(format!(
                    "Which to-do does Sent reply {} belong to? {}",
                    env.key.0,
                    matches.into_iter().collect::<Vec<_>>().join(", ")
                ));
                continue;
            }
            let Some(uid) = matches.first() else { continue };
            let mut r = self.records[uid].clone();
            if self.unresolved.contains(uid)
                || self.store.has_sent_receipt(uid, &env.key).map_err(fail)?
            {
                continue;
            }
            if crate::latest_ask(&r.matter) <= env.date.parse().ok()
                && r.matter.kind == MatterKind::UserAction
                && r.matter.state == State::Open
            {
                r.question = Some(QuestionKind::TurnChange.question(id(), REPLIED.into()));
            }
            let key = MatterKey {
                kind: KeyKind::Mid,
                value: mid.into(),
            };
            if !owners.contains_key(mid) {
                owners.insert(mid.into(), uid.clone());
                r.matter.keys.push(key);
            }
            attach(
                &mut r,
                &message,
                LinkedMail {
                    key: env.key.clone(),
                    message_id: Some(mid.into()),
                    ask: None,
                    sender_domain: None,
                    sent_at: env.date.parse().ok(),
                },
            );
            self.journal(r, CalendarEdit::None).map_err(fail)?;
            linked.insert(env.key.clone());
            self.plan
                .push(format!("Link sent reply {} to {uid}", env.key.0));
        }
        Ok(())
    }
    pub fn answer(&mut self, uid: &str, question_id: &str, answer: Answer) -> Result<()> {
        let mut r = self
            .records
            .get(uid)
            .cloned()
            .ok_or("unknown matter; refresh the agenda")?;
        let q = r
            .question
            .as_ref()
            .filter(|q| q.prompt.id == question_id && q.prompt.answers.contains(&answer))
            .ok_or("the question changed; refresh the agenda")?;
        if !self.in_scope(&r) {
            return Err("the to-do is outside the configured lists".into());
        }
        let deleted = q.kind == QuestionKind::DeletedTodo;
        if self.unresolved.contains(uid) && (!deleted || !self.census_complete) {
            return Err("a to-do could not be read; refresh both lists before answering the deletion question".into());
        }
        if deleted {
            for _ in 0..2 {
                let read = ListedTodos::read(self.backend, &self.roles).map_err(fail)?;
                if !read.complete || read.todos.contains_key(r.todo_uid()) {
                    return Err("deletion is no longer established; refresh both lists".into());
                }
            }
            let calendars = self.backend.calendars().map_err(fail)?;
            let (locations, complete) = outside_locations(self.backend, &calendars, &self.roles);
            if !complete || locations.contains_key(r.todo_uid()) {
                return Err("deletion is no longer established; refresh the agenda".into());
            }
        }
        let original = r
            .cache
            .todo
            .as_ref()
            .ok_or("no calendar snapshot to restore")?;
        if !deleted {
            let live = self
                .backend
                .get(&original.calendar, &original.id)
                .map_err(fail)?;
            if !self
                .roles
                .get(&live.calendar)
                .is_some_and(|role| r.same_step(&live, *role))
            {
                return Err("the question changed; refresh the agenda".into());
            }
        }
        let mut event = original.clone();
        let edit = match answer {
            Answer::Restore => {
                event.id.clear();
                event.revision = None;
                event.uid = format!("stagecoach-step-{}", id());
                event.source = Some(
                    stagecoach_caldav::source::render(&event, r.cache.source.as_deref())
                        .map_err(fail)?,
                );
                r.cache.todo = Some(event);
                CalendarEdit::Create
            }
            Answer::Wait => {
                event.calendar = self.waiting.clone();
                let edit = CalendarEdit::Change(original.clone());
                let updated = proposed_update(original, event, self.dry)?;
                r.calendar = updated.calendar.clone();
                r.cache.todo = Some(updated);
                r.matter.kind = MatterKind::Waiting;
                edit
            }
            Answer::Cancel => {
                r.matter.state = State::Cancelled;
                CalendarEdit::None
            }
            Answer::KeepOpen => CalendarEdit::None,
        };
        r.cache.outcomes.push(Outcome {
            receipt: None,
            id: id(),
            description: format!("{} — {} {answer:?}", r.matter.title, q.prompt.text),
            decision: true,
            status_changed: answer != Answer::KeepOpen,
        });
        r.question = None;
        self.journal(r, edit).map_err(fail)?;
        if answer == Answer::Restore {
            self.unresolved.remove(uid);
        }
        Ok(())
    }
    pub fn memories(self, config: &crate::mem::Config) -> Result<()> {
        if self.dry || config.nmem.is_none() {
            return Ok(());
        }
        flush_memories(self.store.release(), config)
    }
}

pub fn flush_memories(store: &dyn Store, config: &crate::mem::Config) -> Result<()> {
    if config.nmem.is_none() {
        return Ok(());
    }
    let _delivery_lock = store.mem_lock().map_err(fail)?;
    let mut errors = vec![];
    let mut blocked = std::collections::BTreeSet::new();
    for delivery in store.matter_deliveries().map_err(fail)? {
        if blocked.contains(&delivery.uid) {
            continue;
        }
        let result = (|| -> Result<()> {
            let config = crate::mem::Config {
                nmem: config.nmem.clone(),
                space: delivery
                    .space
                    .clone()
                    .unwrap_or_else(|| config.space.clone()),
            };
            if !store
                .claim_matter_delivery(&delivery.outcome.id, &config.space)
                .map_err(fail)?
            {
                return Ok(());
            }
            let before = store.matter(&delivery.uid).map_err(fail)?;
            let mut outcome = delivery.outcome.clone();
            let mut previous = before
                .as_ref()
                .filter(|r| r.cache.mem_space.as_ref() == Some(&config.space))
                .and_then(|r| r.mem_pointer.as_deref());
            if delivery.withdrawn {
                if let Some(id) = delivery.pointer.as_deref() {
                    previous = Some(id);
                    outcome.id = format!("withdrawn-{}", outcome.id);
                    outcome.description = format!("Withdrawn: {}", outcome.description);
                    outcome.status_changed = true;
                }
            }
            let pointer = config.record(store, &delivery.uid, &outcome, previous)?;
            let _lock = store.lock().map_err(fail)?;
            store
                .finish_matter_delivery(&delivery, &config.space, &pointer)
                .map_err(fail)
        })();
        if let Err(error) = result {
            blocked.insert(delivery.uid);
            errors.push(error);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

fn attach(record: &mut Record, message: &Message, mail: LinkedMail) {
    let e = &message.envelope;
    record.cache.mails.push(MailRef {
        key: e.key.0.clone(),
        folder: Some(e.at.folder.clone()),
        subject: e.subject.clone(),
        sender: e.from_addr.clone(),
    });
    record.matter.mails.push(mail);
}

fn proposed_update(old: &Event, mut event: Event, dry: bool) -> Result<Event> {
    if event.calendar != old.calendar {
        if !dry && old.source.is_none() {
            return Err("read the original calendar source before transferring the to-do".into());
        }
        event.uid = format!("stagecoach-step-{}", id());
        event.id.clear();
        event.revision = None;
        event.source =
            Some(stagecoach_caldav::source::render(&event, old.source.as_deref()).map_err(fail)?);
    }
    Ok(event)
}
