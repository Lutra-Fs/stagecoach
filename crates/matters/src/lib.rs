//! Pure mail-to-matter decisions. Callers supply a snapshot and apply a returned
//! link (including its new keys and question) together with the calendar change.
mod keys;
pub use keys::{keys, message_id_str, KeyKind, MatterKey};

use chrono::{DateTime, NaiveDate};
use stagecoach_types::{
    calendar::EventTime, matter::Record, Kind, MailKey, Message, Verdict, VerdictBody,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    hash::Hash,
};

pub use stagecoach_types::matter::{LinkedMail, Matter, MatterKind, State};

#[derive(Default)]
pub(crate) struct MatterIndex {
    by_mail_key: HashMap<MailKey, BTreeSet<String>>,
    by_message_id: HashMap<String, BTreeSet<String>>,
    by_key: HashMap<MatterKey, BTreeSet<String>>,
    open_by_domain: HashMap<String, BTreeSet<String>>,
}

impl MatterIndex {
    pub(crate) fn replace(&mut self, previous: Option<&Matter>, current: &Matter) {
        if let Some(prev) = previous {
            self.remove_matter(prev);
        }
        self.insert_matter(current);
    }

    pub(crate) fn contains_mail_key(&self, key: &MailKey) -> bool {
        self.by_mail_key.contains_key(key)
    }

    pub(crate) fn contains_duplicate(&self, key: &MailKey, mid: Option<&str>) -> bool {
        self.by_mail_key.contains_key(key)
            || mid.is_some_and(|id| self.by_message_id.contains_key(id))
    }

    fn insert_matter(&mut self, matter: &Matter) {
        for mail in &matter.mails {
            self.by_mail_key
                .entry(mail.key.clone())
                .or_default()
                .insert(matter.uid.clone());
            if let Some(mid) = &mail.message_id {
                self.by_message_id
                    .entry(mid.clone())
                    .or_default()
                    .insert(matter.uid.clone());
            }
            if matter.state == State::Open {
                if let Some(domain) = &mail.sender_domain {
                    self.open_by_domain
                        .entry(domain.clone())
                        .or_default()
                        .insert(matter.uid.clone());
                }
            }
        }
        for key in &matter.keys {
            self.by_key
                .entry(key.clone())
                .or_default()
                .insert(matter.uid.clone());
        }
    }

    fn remove_matter(&mut self, matter: &Matter) {
        for mail in &matter.mails {
            remove_uid(&mut self.by_mail_key, &mail.key, &matter.uid);
            if let Some(mid) = &mail.message_id {
                remove_uid(&mut self.by_message_id, mid, &matter.uid);
            }
            if matter.state == State::Open {
                if let Some(domain) = &mail.sender_domain {
                    remove_uid(&mut self.open_by_domain, domain, &matter.uid);
                }
            }
        }
        for key in &matter.keys {
            remove_uid(&mut self.by_key, key, &matter.uid);
        }
    }
}

fn remove_uid<K: Eq + Hash>(map: &mut HashMap<K, BTreeSet<String>>, key: &K, uid: &str) {
    if let Some(uids) = map.get_mut(key) {
        uids.remove(uid);
        if uids.is_empty() {
            map.remove(key);
        }
    }
}

pub struct Context {
    /// Owner's local date at judgment, for a waiting follow-up.
    pub today: NaiveDate,
    /// The caller knows whether the source platform already queues this notice.
    pub platform_mirror: bool,
    pub quotes_owner: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Only an explicit new owner action can change whose turn it is.
    pub kind: Option<MatterKind>,
    pub next_step: Option<String>,
    /// None preserves the current due.
    pub due: Option<EventTime>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Link {
    pub uid: String,
    pub mail: LinkedMail,
    pub new_keys: Vec<MatterKey>,
    pub changes: Changes,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Ambiguous(Vec<String>),
    Nothing,
    Create {
        kind: MatterKind,
        title: String,
        description: String,
        due: Option<EventTime>,
        mail: LinkedMail,
        keys: Vec<MatterKey>,
    },
    Link(Link),
    ReopenThenLink {
        link: Link,
        question: Option<String>,
    },
    Ask {
        link: Link,
        question: String,
    },
}

fn due(raw: &str) -> Option<EventTime> {
    if raw.len() == 10 {
        let date = raw.parse::<NaiveDate>().ok()?;
        return (date.to_string() == raw).then(|| EventTime::Date(raw.into()));
    }
    let raw = raw.to_ascii_uppercase();
    if raw.as_bytes().get(10) != Some(&b'T') {
        return None;
    }
    DateTime::parse_from_rfc3339(&raw).ok()?;
    Some(EventTime::DateTime(raw))
}

pub fn decide(
    matters: &[Matter],
    message: &Message,
    verdict: &Verdict,
    context: &Context,
) -> Decision {
    decide_with(
        message,
        verdict,
        context,
        |key, mid| {
            matters.iter().flat_map(|m| &m.mails).any(|mail| {
                mail.key == *key || (mid.is_some() && mail.message_id.as_deref() == mid)
            })
        },
        None,
        |keys| {
            matters
                .iter()
                .filter(|m| m.keys.iter().any(|k| keys.contains(k)))
                .collect()
        },
        |domain| {
            matters
                .iter()
                .filter(|m| {
                    m.state == State::Open
                        && m.mails
                            .iter()
                            .any(|old| old.sender_domain.as_deref() == Some(domain))
                })
                .map(|m| m.title.as_str())
                .collect()
        },
    )
}

pub(crate) fn decide_indexed(
    records: &BTreeMap<String, Record>,
    index: &MatterIndex,
    message: &Message,
    verdict: &Verdict,
    context: &Context,
    precomputed_keys: Vec<MatterKey>,
) -> Decision {
    decide_with(
        message,
        verdict,
        context,
        |key, mid| index.contains_duplicate(key, mid),
        Some(precomputed_keys),
        |keys| {
            let mut uids = BTreeSet::new();
            for key in keys {
                if let Some(matched) = index.by_key.get(key) {
                    uids.extend(matched.iter().map(String::as_str));
                }
            }
            uids.into_iter()
                .filter_map(|uid| records.get(uid).map(|r| &r.matter))
                .collect()
        },
        |domain| {
            index
                .open_by_domain
                .get(domain)
                .into_iter()
                .flat_map(|uids| uids.iter())
                .filter_map(|uid| records.get(uid).map(|r| r.matter.title.as_str()))
                .collect()
        },
    )
}

fn decide_with<'a>(
    message: &Message,
    verdict: &Verdict,
    context: &Context,
    is_duplicate: impl FnOnce(&MailKey, Option<&str>) -> bool,
    precomputed_keys: Option<Vec<MatterKey>>,
    find_candidates: impl FnOnce(&[MatterKey]) -> Vec<&'a Matter>,
    related_titles: impl FnOnce(&str) -> Vec<&'a str>,
) -> Decision {
    let VerdictBody::Judged {
        kind,
        next_step,
        deadline,
        ..
    } = &verdict.body
    else {
        return Decision::Nothing;
    };
    let envelope = &message.envelope;
    let mid = keys::message_id(&envelope.key);
    if context.platform_mirror || is_duplicate(&envelope.key, mid) {
        return Decision::Nothing;
    }

    let keys = precomputed_keys.unwrap_or_else(|| keys(message, verdict));
    let mail = linked_mail(message, *kind, next_step);
    let deadline = deadline.as_deref().and_then(due);
    let candidates = find_candidates(&keys);
    match candidates.as_slice() {
        [] => {}
        [m] if m.state == State::Cancelled => return Decision::Nothing,
        [matter] => {
            let new_keys = keys
                .into_iter()
                .filter(|k| !matter.keys.contains(k))
                .collect();
            return link(
                matter,
                mail,
                new_keys,
                *kind,
                deadline,
                context.quotes_owner,
            );
        }
        _ => return Decision::Ambiguous(candidates.iter().map(|m| m.uid.clone()).collect()),
    }

    create_with(
        mail,
        keys,
        &envelope.subject,
        *kind,
        deadline,
        related_titles,
    )
}

fn linked_mail(message: &Message, kind: Kind, next_step: &str) -> LinkedMail {
    let envelope = &message.envelope;
    let mid = keys::message_id(&envelope.key);
    LinkedMail {
        key: envelope.key.clone(),
        message_id: mid.map(String::from),
        ask: match kind {
            Kind::UserAction | Kind::Waiting => Some(next_step.into()),
            _ => None,
        },
        sender_domain: envelope
            .from_addr
            .rsplit_once('@')
            .filter(|(user, domain)| !user.is_empty() && !domain.is_empty())
            .map(|(_, domain)| domain.to_ascii_lowercase()),
        sent_at: DateTime::parse_from_rfc3339(&envelope.date).ok(),
    }
}

fn create_with<'a>(
    mail: LinkedMail,
    keys: Vec<MatterKey>,
    subject: &str,
    kind: Kind,
    deadline: Option<EventTime>,
    related_titles: impl FnOnce(&str) -> Vec<&'a str>,
) -> Decision {
    let (kind, due) = match kind {
        Kind::UserAction => (MatterKind::UserAction, deadline),
        Kind::Waiting => (MatterKind::Waiting, None),
        _ => return Decision::Nothing,
    };
    let mut description = mail.ask.clone().unwrap_or_default();
    if let Some(domain) = &mail.sender_domain {
        let mut related = related_titles(domain);
        related.sort_unstable();
        if !related.is_empty() {
            if !description.is_empty() {
                description.push_str("\n\n");
            }
            description.push_str("Possibly related: ");
            description.push_str(&related.join(", "));
        }
    }
    Decision::Create {
        kind,
        title: subject
            .trim()
            .trim_start_matches('\u{feff}')
            .trim()
            .chars()
            .take(120)
            .collect(),
        description,
        due,
        mail,
        keys,
    }
}

const REPLY_QUESTION: &str = "You replied: is this step done?";

fn latest_ask(matter: &Matter) -> Option<DateTime<chrono::FixedOffset>> {
    matter
        .mails
        .iter()
        .filter(|m| m.ask.is_some())
        .filter_map(|m| m.sent_at)
        .max()
}

fn link(
    matter: &Matter,
    mail: LinkedMail,
    new_keys: Vec<MatterKey>,
    kind: Kind,
    due: Option<EventTime>,
    quotes_owner: bool,
) -> Decision {
    let current = latest_ask(matter) <= mail.sent_at;
    let mut changes = Changes::default();
    if current && kind == Kind::UserAction {
        if matter.kind == MatterKind::Waiting {
            changes.kind = Some(MatterKind::UserAction);
        }
        changes.next_step = mail.ask.clone().filter(|step| !step.is_empty());
        changes.due = due;
    }
    let question = if matter.kind == MatterKind::UserAction {
        if current && quotes_owner {
            Some(REPLY_QUESTION.to_owned())
        } else if current && kind == Kind::Waiting {
            Some("Is your step done? Then I'll move it to waiting.".to_owned())
        } else {
            None
        }
    } else {
        None
    };
    let link = Link {
        uid: matter.uid.clone(),
        mail,
        new_keys,
        changes,
    };
    if matter.state == State::Done {
        if current && kind == Kind::UserAction {
            Decision::ReopenThenLink { link, question }
        } else {
            Decision::Link(link)
        }
    } else if let Some(question) = question {
        Decision::Ask { link, question }
    } else {
        Decision::Link(link)
    }
}

pub mod live;
pub mod mem;
mod replies;
pub use replies::quotes_owner;

pub fn local_day(timestamp: i64, zone: &str) -> Result<NaiveDate, String> {
    let zone = stagecoach_calendula::time::timezone(zone).map_err(|e| e.to_string())?;
    Ok(DateTime::from_timestamp(timestamp, 0)
        .ok_or("invalid verdict timestamp")?
        .with_timezone(&zone)
        .date_naive())
}

pub fn briefing(store: &dyn stagecoach_types::Store) -> Result<serde_json::Value, String> {
    let stagecoach_types::matter::MatterCensus {
        mut records,
        calendars: scope,
    } = store.matter_census().map_err(|e| e.to_string())?;
    resolve_mail_locations(store, &mut records)?;
    let mut frozen = Vec::new();
    let mut action = Vec::new();
    let mut waiting = Vec::new();
    for record in records {
        if record.matter.state != State::Open {
            continue;
        }
        let mut row = serde_json::to_value(record.details()).map_err(|e| e.to_string())?;
        row["title"] = serde_json::json!(record.matter.title);
        row["due"] = serde_json::json!(record.cache.todo.as_ref().and_then(|e| e.due.as_ref()));
        let outside = !scope.contains(&record.calendar);
        if outside {
            row["frozen"] = true.into();
            row["calendar"] = record.calendar.into();
            row["question"] = serde_json::Value::Null;
            frozen.push(row);
            continue;
        }
        match record.matter.kind {
            MatterKind::UserAction => action.push(row),
            MatterKind::Waiting => waiting.push(row),
        }
    }
    let mut view = serde_json::json!({"user_action":action,"waiting":waiting});
    if !frozen.is_empty() {
        view["frozen"] = frozen.into();
    }
    Ok(view)
}

pub fn read_records(
    store: &dyn stagecoach_types::Store,
) -> Result<Vec<stagecoach_types::matter::Record>, String> {
    let mut records = store.matters().map_err(|e| e.to_string())?;
    resolve_mail_locations(store, &mut records)?;
    Ok(records)
}

fn resolve_mail_locations(
    store: &dyn stagecoach_types::Store,
    records: &mut [stagecoach_types::matter::Record],
) -> Result<(), String> {
    for record in records {
        for mail in &mut record.cache.mails {
            if let Some(last) = store
                .matter_mail_location(&MailKey(mail.key.clone()))
                .map_err(|e| e.to_string())?
            {
                if record.cache.observed_moves.get(&mail.key) == Some(&last.id) {
                    continue;
                }
                if last.state == stagecoach_types::MoveState::Executed {
                    mail.folder = Some(last.to);
                } else {
                    mail.folder = None;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use stagecoach_types::{matter::Cache, Envelope, Location};

    fn test_message(key: &str, from: &str, subject: &str, parents: &[&str]) -> Message {
        Message {
            envelope: Envelope {
                key: MailKey(key.into()),
                at: Location {
                    folder: "Inbox".into(),
                    id: key.into(),
                },
                from_name: String::new(),
                from_addr: from.into(),
                date: "2026-11-24T12:00:00Z".into(),
                subject: subject.into(),
                seen: false,
                flagged: false,
                has_attachment: false,
            },
            body_text: String::new(),
            attachments: vec![],
            list_id: None,
            in_reply_to: parents.iter().map(|p| MailKey((*p).into())).collect(),
            references: vec![],
        }
    }

    fn test_verdict(key: &str, kind: Kind, step: &str, deadline: Option<&str>) -> Verdict {
        Verdict {
            key: MailKey(key.into()),
            model: "fixture".into(),
            policy: "p1".into(),
            score: None,
            at: 0,
            body: VerdictBody::Judged {
                kind,
                folder: None,
                content_class: "general".into(),
                suggest_delete: false,
                next_step: step.into(),
                deadline: deadline.map(String::from),
                events: vec![],
                attachment_unread: false,
            },
        }
    }

    fn test_context() -> Context {
        Context {
            today: "2026-12-28".parse().unwrap(),
            platform_mirror: false,
            quotes_owner: false,
        }
    }

    fn wrap_record(matter: Matter) -> Record {
        Record {
            matter,
            calendar: "action".into(),
            cache: Cache::default(),
            question: None,
            mem_pointer: None,
        }
    }

    fn build_records_and_index(matters: Vec<Matter>) -> (BTreeMap<String, Record>, MatterIndex) {
        let mut records = BTreeMap::new();
        let mut index = MatterIndex::default();
        for matter in matters {
            let uid = matter.uid.clone();
            index.replace(None, &matter);
            records.insert(uid, wrap_record(matter));
        }
        (records, index)
    }

    fn assert_parity(
        records: &BTreeMap<String, Record>,
        index: &MatterIndex,
        message: &Message,
        verdict: &Verdict,
        context: &Context,
    ) -> Decision {
        let models: Vec<Matter> = records.values().map(|r| r.matter.clone()).collect();
        let expected = decide(&models, message, verdict, context);
        let actual = decide_indexed(
            records,
            index,
            message,
            verdict,
            context,
            keys(message, verdict),
        );
        assert_eq!(actual, expected);
        actual
    }

    #[test]
    fn decide_indexed_matches_decide_across_rules() {
        let m_open_z = Matter {
            uid: "m-open-z".into(),
            title: "Zebra invoice".into(),
            kind: MatterKind::UserAction,
            state: State::Open,
            keys: vec![MatterKey {
                kind: KeyKind::Mid,
                value: "z@example.test".into(),
            }],
            mails: vec![LinkedMail {
                key: MailKey("z@example.test".into()),
                message_id: Some("z@example.test".into()),
                ask: Some("Pay Z".into()),
                sender_domain: Some("acme.example.test".into()),
                sent_at: Some("2026-11-20T10:00:00Z".parse().unwrap()),
            }],
        };
        let m_open_a = Matter {
            uid: "m-open-a".into(),
            title: "Alpha contract".into(),
            kind: MatterKind::Waiting,
            state: State::Open,
            keys: vec![MatterKey {
                kind: KeyKind::Mid,
                value: "a@example.test".into(),
            }],
            mails: vec![LinkedMail {
                key: MailKey("other-source-key".into()),
                message_id: Some("a-mid@example.test".into()),
                ask: Some("Wait A".into()),
                sender_domain: Some("acme.example.test".into()),
                sent_at: Some("2026-11-21T10:00:00Z".parse().unwrap()),
            }],
        };
        let m_cancelled = Matter {
            uid: "m-cancelled".into(),
            title: "Cancelled task".into(),
            kind: MatterKind::UserAction,
            state: State::Cancelled,
            keys: vec![MatterKey {
                kind: KeyKind::Mid,
                value: "cancelled@example.test".into(),
            }],
            mails: vec![LinkedMail {
                key: MailKey("cancelled@example.test".into()),
                message_id: Some("cancelled@example.test".into()),
                ask: Some("Skip".into()),
                sender_domain: Some("acme.example.test".into()),
                sent_at: Some("2026-11-22T10:00:00Z".parse().unwrap()),
            }],
        };
        let m_done = Matter {
            uid: "m-done".into(),
            title: "Done task".into(),
            kind: MatterKind::UserAction,
            state: State::Done,
            keys: vec![MatterKey {
                kind: KeyKind::Mid,
                value: "done@example.test".into(),
            }],
            mails: vec![LinkedMail {
                key: MailKey("done@example.test".into()),
                message_id: Some("done@example.test".into()),
                ask: Some("Old ask".into()),
                sender_domain: Some("acme.example.test".into()),
                sent_at: Some("2026-11-22T10:00:00Z".parse().unwrap()),
            }],
        };

        let (records, index) =
            build_records_and_index(vec![m_open_z, m_open_a, m_cancelled, m_done]);
        let ctx = test_context();

        // 1. Duplicate by MailKey
        let dup_key = test_message("z@example.test", "ann@acme.example.test", "Dup", &[]);
        let d = assert_parity(
            &records,
            &index,
            &dup_key,
            &test_verdict("z@example.test", Kind::UserAction, "Pay", None),
            &ctx,
        );
        assert_eq!(d, Decision::Nothing);

        // 2. Duplicate by normalized message_id with different MailKey
        let dup_mid = test_message("<a-mid@example.test>", "ann@acme.example.test", "Dup", &[]);
        let d = assert_parity(
            &records,
            &index,
            &dup_mid,
            &test_verdict("<a-mid@example.test>", Kind::UserAction, "Pay", None),
            &ctx,
        );
        assert_eq!(d, Decision::Nothing);

        // 3. Multi-key ambiguity returns sorted UIDs
        let ambig = test_message(
            "ambig@example.test",
            "ann@other.example.test",
            "Both",
            &["z@example.test", "a@example.test"],
        );
        let d = assert_parity(
            &records,
            &index,
            &ambig,
            &test_verdict("ambig@example.test", Kind::UserAction, "Check", None),
            &ctx,
        );
        assert_eq!(
            d,
            Decision::Ambiguous(vec!["m-open-a".into(), "m-open-z".into()])
        );

        // 4. Cancelled matter yields Nothing
        let cancelled_reply = test_message(
            "reply-cancelled@example.test",
            "ann@other.example.test",
            "Re: Cancelled",
            &["cancelled@example.test"],
        );
        let d = assert_parity(
            &records,
            &index,
            &cancelled_reply,
            &test_verdict(
                "reply-cancelled@example.test",
                Kind::UserAction,
                "Revive",
                None,
            ),
            &ctx,
        );
        assert_eq!(d, Decision::Nothing);

        // 5. Reopened Done matter yields ReopenThenLink
        let reopen_reply = test_message(
            "reply-done@example.test",
            "ann@other.example.test",
            "Re: Done",
            &["done@example.test"],
        );
        let d = assert_parity(
            &records,
            &index,
            &reopen_reply,
            &test_verdict(
                "reply-done@example.test",
                Kind::UserAction,
                "Do again",
                None,
            ),
            &ctx,
        );
        assert!(matches!(d, Decision::ReopenThenLink { .. }));

        // 6. Create includes sorted Possibly related titles from Open matters only
        let fresh = test_message(
            "fresh@example.test",
            "bob@acme.example.test",
            "New ask",
            &[],
        );
        let d = assert_parity(
            &records,
            &index,
            &fresh,
            &test_verdict("fresh@example.test", Kind::UserAction, "Handle this", None),
            &ctx,
        );
        let Decision::Create { description, .. } = d else {
            panic!("expected Create, got {d:?}");
        };
        assert_eq!(
            description,
            "Handle this\n\nPossibly related: Alpha contract, Zebra invoice"
        );
    }

    #[test]
    fn matter_index_replace_updates_open_by_domain_on_cancel_and_reopen() {
        let mut open_matter = Matter {
            uid: "m-1".into(),
            title: "Open task".into(),
            kind: MatterKind::UserAction,
            state: State::Open,
            keys: vec![MatterKey {
                kind: KeyKind::Mid,
                value: "m1@example.test".into(),
            }],
            mails: vec![LinkedMail {
                key: MailKey("m1@example.test".into()),
                message_id: Some("m1@example.test".into()),
                ask: Some("Do 1".into()),
                sender_domain: Some("acme.example.test".into()),
                sent_at: Some("2026-11-20T10:00:00Z".parse().unwrap()),
            }],
        };
        let mut done_matter = Matter {
            uid: "m-2".into(),
            title: "Reopened task".into(),
            kind: MatterKind::UserAction,
            state: State::Done,
            keys: vec![MatterKey {
                kind: KeyKind::Mid,
                value: "m2@example.test".into(),
            }],
            mails: vec![LinkedMail {
                key: MailKey("m2@example.test".into()),
                message_id: Some("m2@example.test".into()),
                ask: Some("Do 2".into()),
                sender_domain: Some("acme.example.test".into()),
                sent_at: Some("2026-11-20T10:00:00Z".parse().unwrap()),
            }],
        };
        let (mut records, mut index) =
            build_records_and_index(vec![open_matter.clone(), done_matter.clone()]);
        let ctx = test_context();
        let probe = test_message("probe@example.test", "new@acme.example.test", "Probe", &[]);
        let probe_v = test_verdict("probe@example.test", Kind::UserAction, "Check", None);

        // Initially only Open task is related
        let Decision::Create { description, .. } =
            assert_parity(&records, &index, &probe, &probe_v, &ctx)
        else {
            panic!("expected Create");
        };
        assert_eq!(description, "Check\n\nPossibly related: Open task");

        // Cancel open_matter -> removed from open_by_domain
        let prev = open_matter.clone();
        open_matter.state = State::Cancelled;
        index.replace(Some(&prev), &open_matter);
        records.insert(open_matter.uid.clone(), wrap_record(open_matter));
        let Decision::Create { description, .. } =
            assert_parity(&records, &index, &probe, &probe_v, &ctx)
        else {
            panic!("expected Create");
        };
        assert_eq!(description, "Check");

        // Reopen done_matter -> added to open_by_domain
        let prev = done_matter.clone();
        done_matter.state = State::Open;
        index.replace(Some(&prev), &done_matter);
        records.insert(done_matter.uid.clone(), wrap_record(done_matter));
        let Decision::Create { description, .. } =
            assert_parity(&records, &index, &probe, &probe_v, &ctx)
        else {
            panic!("expected Create");
        };
        assert_eq!(description, "Check\n\nPossibly related: Reopened task");
    }
}
