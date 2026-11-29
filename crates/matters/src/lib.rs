//! Pure mail-to-matter decisions. Callers supply a snapshot and apply a returned
//! link (including its new keys and question) together with the calendar change.
mod keys;
pub use keys::{keys, KeyKind, MatterKey};

use chrono::{DateTime, Days, NaiveDate};
use stagecoach_types::{calendar::EventTime, Kind, MailKey, Message, Verdict, VerdictBody};

pub use stagecoach_types::matter::{LinkedMail, Matter, MatterKind, State};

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
    if context.platform_mirror
        || matters.iter().flat_map(|m| &m.mails).any(|mail| {
            mail.key == envelope.key || (mid.is_some() && mail.message_id.as_deref() == mid)
        })
    {
        return Decision::Nothing;
    }

    let keys = keys(message, verdict);
    let mail = linked_mail(message, *kind, next_step);
    let deadline = deadline.as_deref().and_then(due);
    let candidates: Vec<_> = matters
        .iter()
        .filter(|m| m.keys.iter().any(|k| keys.contains(k)))
        .collect();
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

    create(
        matters,
        mail,
        keys,
        &envelope.subject,
        *kind,
        deadline,
        context.today,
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

fn create(
    matters: &[Matter],
    mail: LinkedMail,
    keys: Vec<MatterKey>,
    subject: &str,
    kind: Kind,
    deadline: Option<EventTime>,
    today: NaiveDate,
) -> Decision {
    let (kind, due) = match kind {
        Kind::UserAction => (MatterKind::UserAction, deadline),
        Kind::Waiting => (
            MatterKind::Waiting,
            today
                .checked_add_days(Days::new(7))
                .map(|day| EventTime::Date(day.to_string())),
        ),
        _ => return Decision::Nothing,
    };
    let mut description = mail.ask.clone().unwrap_or_default();
    if let Some(domain) = &mail.sender_domain {
        let mut related: Vec<_> = matters
            .iter()
            .filter(|m| {
                m.state == State::Open
                    && m.mails
                        .iter()
                        .any(|old| old.sender_domain.as_ref() == Some(domain))
            })
            .map(|m| m.title.as_str())
            .collect();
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

fn turn_question(id: String, text: String) -> stagecoach_types::matter::Question {
    use stagecoach_types::matter::{Answer, Question};
    Question {
        id,
        text,
        answers: vec![Answer::Wait, Answer::KeepOpen],
    }
}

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
        Decision::ReopenThenLink { link, question }
    } else if let Some(question) = question {
        Decision::Ask { link, question }
    } else {
        Decision::Link(link)
    }
}

pub mod import;
pub mod live;
pub mod mem;
mod replies;

pub fn local_day(timestamp: i64, zone: &str) -> Result<NaiveDate, String> {
    let zone = stagecoach_calendula::time::timezone(zone).map_err(|e| e.to_string())?;
    Ok(DateTime::from_timestamp(timestamp, 0)
        .ok_or("invalid verdict timestamp")?
        .with_timezone(&zone)
        .date_naive())
}

// The briefing is an offline read. Calendar display names need the directory to
// resolve, so keep the group IDs from the last live census.
const LIST_SCOPE: &str = "matters.list_scope";

pub fn briefing(store: &dyn stagecoach_types::Store) -> Result<serde_json::Value, String> {
    let scope: Option<std::collections::BTreeSet<String>> = store
        .get_setting(LIST_SCOPE)
        .map_err(|e| e.to_string())?
        .map(|raw| serde_json::from_str(&raw))
        .transpose()
        .map_err(|e| format!("cannot read matter list scope: {e}"))?;
    let mut frozen = Vec::new();
    let mut action = Vec::new();
    let mut waiting = Vec::new();
    for record in read_records(store)? {
        if record.matter.state != State::Open {
            continue;
        }
        let mut row = serde_json::to_value(record.details()).map_err(|e| e.to_string())?;
        row["title"] = serde_json::json!(record.matter.title);
        row["due"] = serde_json::json!(record.cache.todo.as_ref().and_then(|e| e.due.as_ref()));
        // In older snapshots an observed move outside changed the record's
        // calendar while preserving the last in-scope to-do for restoration.
        let outside = scope.as_ref().map_or_else(
            || {
                record
                    .cache
                    .todo
                    .as_ref()
                    .is_some_and(|t| t.calendar != record.calendar)
            },
            |lists| !lists.contains(&record.calendar),
        );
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
    for record in &mut records {
        for mail in &mut record.cache.mails {
            if let Some(last) = store
                .matter_mail_location(&MailKey(mail.key.clone()))
                .map_err(|e| e.to_string())?
            {
                if last.state == stagecoach_types::MoveState::Executed {
                    mail.folder = Some(last.to);
                } else {
                    mail.folder = None;
                }
            }
        }
    }
    Ok(records)
}
