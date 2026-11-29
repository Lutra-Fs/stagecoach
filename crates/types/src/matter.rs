use crate::{calendar::Event, MailKey};
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use std::fmt;
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MatterKind {
    UserAction,
    Waiting,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Open,
    Done,
    Cancelled,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct LinkedMail {
    pub key: MailKey,
    pub message_id: Option<String>,
    /// None for news, Some for an ask even when the judge gave no step text.
    pub ask: Option<String>,
    pub sender_domain: Option<String>,
    pub sent_at: Option<DateTime<FixedOffset>>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Matter {
    pub uid: String,
    pub title: String,
    pub kind: MatterKind,
    pub state: State,
    pub keys: Vec<MatterKey>,
    pub mails: Vec<LinkedMail>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyKind {
    Mid,
    Order,
    Ticket,
    Quote,
    Request,
    Survey,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Hash)]
pub struct MatterKey {
    pub kind: KeyKind,
    pub value: String,
}

impl fmt::Display for MatterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let prefix = match self.kind {
            KeyKind::Mid => "mid",
            KeyKind::Order => "order",
            KeyKind::Ticket => "ticket",
            KeyKind::Quote => "quote",
            KeyKind::Request => "request",
            KeyKind::Survey => "survey",
        };
        write!(f, "{prefix}:{}", self.value)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
pub struct MailRef {
    pub key: String,
    /// None when a recorded move left the current folder uncertain.
    pub folder: Option<String>,
    pub sender: String,
    pub subject: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Wait,
    KeepOpen,
    Restore,
    Cancel,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
pub struct Question {
    pub text: String,
    pub answers: Vec<Answer>,
    /// Identifies this occurrence even if a later reply asks the same question.
    pub id: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    TurnChange,
    DeletedTodo,
}

impl QuestionKind {
    /// Only records written before kinds were stored use wording as a discriminator.
    pub fn from_legacy_text(text: &str) -> Self {
        match text {
            "The to-do was deleted: not doing it, or deleted by mistake?" => Self::DeletedTodo,
            _ => Self::TurnChange,
        }
    }

    pub fn question(self, id: String, text: String) -> StoredQuestion {
        let answers = match self {
            Self::TurnChange => vec![Answer::Wait, Answer::KeepOpen],
            Self::DeletedTodo => vec![Answer::Cancel, Answer::Restore],
        };
        StoredQuestion {
            kind: self,
            prompt: Question { text, answers, id },
        }
    }
}

/// Durable form shared by the matter store and undo snapshots.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "QuestionInput")]
pub struct StoredQuestion {
    pub kind: QuestionKind,
    #[serde(flatten)]
    pub prompt: Question,
}

#[derive(Deserialize)]
struct QuestionInput {
    kind: Option<QuestionKind>,
    #[serde(flatten)]
    prompt: Question,
}

impl From<QuestionInput> for StoredQuestion {
    fn from(input: QuestionInput) -> Self {
        let kind = input
            .kind
            .unwrap_or_else(|| QuestionKind::from_legacy_text(&input.prompt.text));
        Self {
            kind,
            prompt: input.prompt,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Details {
    pub uid: String,
    pub next_step: Option<String>,
    pub question: Option<Question>,
    pub mails: Vec<MailRef>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Outcome {
    #[serde(default)]
    pub receipt: Option<i64>,
    pub id: String,
    pub description: String,
    pub decision: bool,
    #[serde(default)]
    pub status_changed: bool,
}
/// Offline view of the records and the configured calendars from the same census.
pub struct MatterCensus {
    pub records: Vec<Record>,
    /// Older databases may have no recorded scope.
    pub calendars: Option<std::collections::BTreeSet<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record<Q = StoredQuestion> {
    pub matter: Matter,
    pub calendar: String,
    pub question: Option<Q>,
    pub mem_pointer: Option<String>,
    pub cache: Cache,
}
/// A delivery survives removal of its originating matter during undo.
#[derive(Debug, Clone)]
pub struct Delivery {
    pub uid: String,
    pub outcome: Outcome,
    pub space: Option<String>,
    pub pointer: Option<String>,
    pub withdrawn: bool,
}
/// Last observed fields allow a deleted to-do to be displayed and restored.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Cache {
    #[serde(default)]
    pub mem_space: Option<String>,
    #[serde(default)]
    pub version: String,
    pub todo: Option<Event>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub owner_due: bool,
    #[serde(default)]
    pub owner_description: bool,
    pub mails: Vec<MailRef>,
    pub outcomes: Vec<Outcome>,
}
pub fn sent_receipt(uid: &str, key: &str) -> String {
    format!("matters.sent.applied.{}:{uid}{key}", uid.len())
}
impl<Q> Record<Q> {
    pub fn map_question<T>(self, map: impl FnOnce(Q) -> T) -> Record<T> {
        Record {
            matter: self.matter,
            calendar: self.calendar,
            question: self.question.map(map),
            mem_pointer: self.mem_pointer,
            cache: self.cache,
        }
    }

    pub fn todo_uid(&self) -> &str {
        self.cache
            .todo
            .as_ref()
            .map_or(&self.matter.uid, |e| &e.uid)
    }
}
impl Record {
    pub fn asks_about_deletion(&self) -> bool {
        self.question
            .as_ref()
            .is_some_and(|q| q.kind == QuestionKind::DeletedTodo)
    }

    pub fn same_step(&self, todo: &Event, role: MatterKind) -> bool {
        self.cache.todo.as_ref().is_some_and(|old| {
            self.matter.kind == role
                && old.uid == todo.uid
                && old.calendar == todo.calendar
                && old.description == todo.description
                && old.status == todo.status
                && old.revision == todo.revision
        })
    }

    pub fn details(&self) -> Details {
        Details {
            uid: self.matter.uid.clone(),
            next_step: self.cache.todo.as_ref().and_then(|e| e.description.clone()),
            question: self.question.as_ref().map(|q| q.prompt.clone()),
            mails: self.cache.mails.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn old_undo_snapshots_keep_question_identity_and_allowed_answers() {
        let mut snapshot = json!({
            "matter":{"uid":"task","title":"Review","kind":"waiting","state":"open","keys":[],"mails":[]},
            "calendar":"Tasks","mem_pointer":null,"cache":{"todo":null,"mails":[],"outcomes":[]},
            "question":{"id":"before","text":"The to-do was deleted: not doing it, or deleted by mistake?","answers":["restore"]}
        });
        let previous: Record = serde_json::from_value(snapshot.clone()).unwrap();
        assert!(previous.asks_about_deletion());
        assert_eq!(
            serde_json::to_value(previous.details()).unwrap()["question"],
            snapshot["question"]
        );
        snapshot["question"]["kind"] = json!("unsupported");
        assert!(serde_json::from_value::<Record>(snapshot).is_err());
    }
}
