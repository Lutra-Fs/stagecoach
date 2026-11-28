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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub matter: Matter,
    pub calendar: String,
    pub question: Option<Question>,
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
impl Record {
    pub fn todo_uid(&self) -> &str {
        self.cache
            .todo
            .as_ref()
            .map_or(&self.matter.uid, |e| &e.uid)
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
            question: self.question.clone(),
            mails: self.cache.mails.clone(),
        }
    }
}
