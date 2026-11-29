//! The contracts every other crate builds on. FROZEN during parallel work: implementers do not edit this crate;
//! they report a needed change to the coordinator instead.
//!
//! Core is synchronous (like rsync: one process, one pass). The MCP server wraps calls in `spawn_blocking`.

use serde::{Deserialize, Serialize};

pub const INBOX: &str = "Inbox";
pub const ARCHIVE: &str = "Archive";
pub const TRASH: &str = "Trash";

/// Durable identity of a mail across folders: the RFC 5322 Message-ID without angle brackets, or, when the header is
/// missing or malformed, `sha256:` + lowercase hex of UTF-8 `date + "\n" + from_addr + "\n" + subject`
/// with no final newline. `from_addr` is the first sender's email address, unchanged; missing fields are empty.
/// No case folding or date normalization. Message-ID comments/CFWS are removed, quoted tokens preserved.
/// Never an IMAP UID.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
pub struct MailKey(pub String);

/// Where a mail is right now. `id` is the backend's per-folder id (an IMAP UID): valid only inside `folder`, and only
/// until the mail moves. Resolve it again (`MailBackend::find`) before every operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Location {
    pub folder: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Envelope {
    pub key: MailKey,
    pub at: Location,
    pub from_name: String,
    pub from_addr: String,
    pub subject: String,
    /// RFC 3339, as sent; empty when the backend has no parseable date. Never fabricate a timestamp.
    pub date: String,
    pub seen: bool,
    pub flagged: bool,
    pub has_attachment: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub filename: String,
    pub content_type: String,
    /// Extracted text when the part could be read; `None` means unreadable (never a reason to fail the mail).
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    #[serde(default)]
    pub list_id: Option<String>,
    #[serde(default)]
    pub in_reply_to: Vec<MailKey>,
    #[serde(default)]
    pub references: Vec<MailKey>,
    pub envelope: Envelope,
    pub body_text: String,
    pub attachments: Vec<Attachment>,
}

impl Message {
    /// All unread attachments protect against automatic moves, including images.
    /// Classification may still use the available body and readable attachments.
    pub fn has_unread_attachments(&self) -> bool {
        self.attachments
            .iter()
            .any(|attachment| attachment.text.is_none())
    }
}

// ------------------------------------------------------------------ backends

#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    /// The service is unreachable or refuses us (network, auth, rate limit). Stop the run; blame no mail.
    #[error("mail service failure: {0}")]
    Service(String),
    /// This one mail or folder is the problem (gone, unreadable).
    #[error("not found: {0}")]
    NotFound(String),
    #[error("{0}")]
    Other(String),
}

/// Exact user-visible mail content. Reply identity is resolved afresh in reply_folder;
/// backends preserve threading but must not append quotes, signatures or recipients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailComposition {
    pub to: String,
    pub subject: String,
    pub body: String,
    pub reply_key: Option<String>,
    pub reply_folder: Option<String>,
}

/// Durable identity of a saved draft, never a cached per-folder UID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedDraft {
    pub key: MailKey,
    pub folder: String,
}

pub trait MailBackend {
    /// Save without sending, returning a durable identity usable by delete_draft.
    /// Any uncertain outcome after possible submission is Service, never automatically retried.
    fn save_draft(&self, _mail: &MailComposition) -> Result<SavedDraft, BackendError>;
    /// Resolve the draft by durable identity before deleting it (moving to trash is sufficient).
    /// Absence is success; ambiguous identity must fail without deleting. Never retry an uncertain write.
    fn delete_draft(&self, _draft: &SavedDraft) -> Result<(), BackendError>;
    /// Submit this composition once. Success means accepted, not delivered.
    /// Failure after possible submission, including a failed sent-copy save, is Service;
    /// callers MUST NOT retry automatically because delivery may already have happened.
    fn send(&self, _mail: &MailComposition) -> Result<(), BackendError>;
    /// Newest first, unknown dates last. `limit` caps the page; `usize::MAX` requests a complete census.
    /// A complete census must come from one response, or fail; never silently truncate or combine offset pages.
    fn list(&self, folder: &str, limit: usize) -> Result<Vec<Envelope>, BackendError>;
    /// Newest Sent envelopes for reply evidence. A backend with per-envelope parse errors
    /// returns the valid rows and the count of unreadable rows. Location censuses stay strict.
    fn recent_sent(&self, limit: usize) -> Result<(Vec<Envelope>, usize), BackendError> {
        self.list("Sent", limit).map(|rows| (rows, 0))
    }
    fn read(&self, at: &Location) -> Result<Message, BackendError>;
    /// Where is this mail inside `folder`, if it is there?
    fn find(&self, folder: &str, key: &MailKey) -> Result<Option<Location>, BackendError>;
    /// Move one mail. Success means the backend accepted it; callers verify with `find`.
    fn move_mail(&self, at: &Location, to_folder: &str) -> Result<(), BackendError>;
    fn folders(&self) -> Result<Vec<String>, BackendError>;
    /// Search one folder with the backend's own query language (for himalaya: `from alice and subject report`).
    /// Newest first.
    fn search(
        &self,
        _folder: &str,
        _query: &str,
        _limit: usize,
    ) -> Result<Vec<Envelope>, BackendError>;
}

// ------------------------------------------------------------------ verdicts

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The person owes a step.
    UserAction,
    /// Someone else owes the person something.
    Waiting,
    OptionalReading,
    Reference,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum VerdictBody {
    Judged {
        kind: Kind,
        /// One of the configured business folders, or `None`.
        folder: Option<String>,
        /// newsletter | voucher | entitlement | action | general ...: free text class, used by auto-move scopes.
        content_class: String,
        suggest_delete: bool,
        /// One line: what the person should do, when `kind` is user_action or waiting.
        next_step: String,
        /// The person's own due date for the step: `YYYY-MM-DD`, or an RFC 3339 date-time
        /// with an explicit offset. Null unless `kind` is user_action; the judge drops any
        /// other kind's value to null in one place. Absent in verdicts stored before the
        /// field existed, so old rows read unchanged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deadline: Option<String>,
        /// At least one attachment could not be read. Such a mail is never auto-moved.
        attachment_unread: bool,
    },
    /// The model answered but the answer was unusable, twice. Retried only after `retry_after`.
    Unjudgeable {
        error: String,
        fail_count: u32,
        /** epoch seconds */
        retry_after: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    /// Second opinion at judgment time; absent when disabled or unsuccessful.
    #[serde(default)]
    pub score: Option<f32>,
    pub key: MailKey,
    pub body: VerdictBody,
    pub model: String,
    /// Hash of the policy text the verdict was made under; a policy change makes unjudgeable verdicts retryable.
    pub policy: String,
    /// epoch seconds
    pub at: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum JudgeError {
    /// Local configuration or a request the endpoint refuses. Report immediately.
    #[error("classifier service failure: {0}")]
    Configuration(String),
    /// An unavailable service. Writable sync tracks consecutive outages.
    #[error("classifier service failure: {0}")]
    Service(String),
    /// The mail itself could not be judged (invalid output twice). Becomes an `Unjudgeable` verdict.
    #[error("cannot judge this mail: {0}")]
    Mail(String),
}

/// An owner move or undo derived from the protective log and prior verdict.
/// Sender and subject are empty when the log has no message metadata; `now` is unknown
/// because a folder move does not establish a new classification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Correction {
    pub key: MailKey,
    pub from_addr: String,
    pub subject: String,
    pub was: Option<Kind>,
    pub now: Option<Kind>,
    pub note: String,
    pub at: i64,
}

pub const CORRECTION_EXAMPLE_LIMIT: usize = 20;

/// Maximum size of the Sent inventory used to correlate a reply with a matter.
pub const SENT_PAGE_SIZE: usize = 60;

/// Most changes in one change set. Undo reverses a whole set, and MCP undo accepts at most this many.
pub const SET_CAPACITY: usize = 20;

pub trait Judge {
    fn judge(&self, mail: &Message, examples: &[Correction]) -> Result<VerdictBody, JudgeError>;
    fn model(&self) -> String;
    fn policy_hash(&self) -> String;
}

/// Optional second opinion: "does this mail leave the person with an unfinished step?" 0.0..1.0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Score {
    /// No scorer configured: the rule is skipped and auto-moves stay within the narrow default scope.
    Disabled,
    Ok(f32),
    /// Configured but not answering: the mail stays.
    Failing,
}

pub trait Scorer {
    fn score(&self, mail: &Message) -> Score;
}

// ------------------------------------------------------------------ decisions and moves

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Decision {
    Stay {
        reason: StayReason,
    },
    /// The person undid a tidy-up of this mail: never touch it again.
    HandsOff,
    Move {
        to: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StayReason {
    Flagged,
    Unjudged,
    Todo,
    Waiting,
    MaybeTodo,
    Unsure,
    UnreadOptional,
    AttachmentUnread,
    /// Movable by the rules, but outside the configured auto-move scope.
    OutOfScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MoveState {
    /// Written before the backend is asked. An `Intent` found at start-up must be reconciled.
    Intent,
    Executed,
    /// The backend refused, or the mail was not where the plan said. Nothing changed.
    Rejected,
    /// Asked, but the mail is in neither folder afterwards. Needs a person.
    Unverified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MoveRecord {
    pub set_id: Option<String>,
    pub label: Option<String>,
    pub id: i64,
    pub key: MailKey,
    pub from: String,
    pub to: String,
    /// "sync", "mcp", "cli": who asked.
    pub via: String,
    pub state: MoveState,
    /// The id of the move that reversed this one.
    pub undone_by: Option<i64>,
    /// For an undo: the id of the move this one reverses. Written with the intent, so a crash cannot lose the link.
    pub reverses: Option<i64>,
    pub at: i64,
}

/// Protective draft or confirmation row. Payload and token material are private.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboxRecord {
    pub id: String,
    pub set_id: String,
    pub subject: String,
    pub kind: String,
    pub state: String,
    pub payload: String,
    pub backend_id: Option<String>,
    pub token_hash: Option<Vec<u8>>,
    pub expires: i64,
    pub result: Option<String>,
    pub at: i64,
}

mod change;
pub use change::{remaining_set_capacity, ChangeRecord, OutboxState, UndoSlot};

/// The operation lock and the exact store that granted it. Taking the store from this
/// guard keeps a locked write from using a different database handle by mistake.
pub struct OpLockGuard<'a> {
    store: &'a dyn Store,
    _lock: Box<dyn Send>,
}

impl<'a> OpLockGuard<'a> {
    pub fn acquire(store: &'a dyn Store) -> anyhow_free::Result<Self> {
        Ok(Self {
            store,
            _lock: store.lock()?,
        })
    }

    /// Release the non-reentrant operation lock before a later operation takes it again.
    pub fn release(self) -> &'a dyn Store {
        self.store
    }
}

impl<'a> std::ops::Deref for OpLockGuard<'a> {
    type Target = dyn Store + 'a;
    fn deref(&self) -> &Self::Target {
        self.store
    }
}

/// Local observations, queued matter inputs and protective history. See README for retention.
pub trait Store {
    fn matter_deliveries(&self) -> anyhow_free::Result<Vec<matter::Delivery>> {
        Ok(vec![])
    }
    fn claim_matter_delivery(&self, _id: &str, _space: &str) -> anyhow_free::Result<bool> {
        Ok(false)
    }
    fn finish_matter_delivery(
        &self,
        _delivery: &matter::Delivery,
        _space: &str,
        _pointer: &str,
    ) -> anyhow_free::Result<()> {
        Err(anyhow_free::StoreError(
            "matter delivery unavailable".into(),
        ))
    }
    fn publish_matter_mail(
        &self,
        mail: &Message,
        verdict: &Verdict,
        set: &str,
    ) -> anyhow_free::Result<()> {
        self.publish_judgment(verdict, Some((mail, set)))
    }
    fn publish_judgment(
        &self,
        verdict: &Verdict,
        input: Option<(&Message, &str)>,
    ) -> anyhow_free::Result<()> {
        if input.is_none() {
            return self.put_verdict(verdict);
        }
        Err(anyhow_free::StoreError("matter storage unavailable".into()))
    }
    fn matter_mail_location(&self, key: &MailKey) -> anyhow_free::Result<Option<MoveRecord>> {
        Ok(self
            .recent_moves(usize::MAX)?
            .into_iter()
            .find(|m| &m.key == key && m.state != MoveState::Rejected))
    }
    fn matter_inputs(&self) -> anyhow_free::Result<Vec<(Message, Verdict, Option<String>)>> {
        Err(anyhow_free::StoreError("matter storage unavailable".into()))
    }
    fn sent_header(&self, key: &MailKey) -> anyhow_free::Result<Option<Message>>;
    fn cache_sent_header(&self, header: &Message) -> anyhow_free::Result<()>;
    fn has_sent_receipt(&self, uid: &str, key: &MailKey) -> anyhow_free::Result<bool>;
    fn handoff_matter_mail(&self, _: &MailKey) -> anyhow_free::Result<()> {
        Err(anyhow_free::StoreError("matter storage unavailable".into()))
    }
    fn finish_matter_mail(&self, _: &MailKey) -> anyhow_free::Result<()> {
        Err(anyhow_free::StoreError("matter storage unavailable".into()))
    }
    fn commit_matter(
        &self,
        uid: &str,
        record: Option<&matter::Record>,
        change: &calendar::CalendarChange,
    ) -> anyhow_free::Result<calendar::CalendarChange> {
        self.commit_matter_changes(uid, record, change, &[])
    }
    /// Settle all receipts for one correction in the same transaction as the restored binding.
    fn commit_matter_changes(
        &self,
        _uid: &str,
        _record: Option<&matter::Record>,
        _change: &calendar::CalendarChange,
        _settled: &[i64],
    ) -> anyhow_free::Result<calendar::CalendarChange> {
        Err(anyhow_free::StoreError("matter storage unavailable".into()))
    }
    fn matters(&self) -> anyhow_free::Result<Vec<matter::Record>> {
        Err(anyhow_free::StoreError("matter storage unavailable".into()))
    }
    fn matter_census(&self) -> anyhow_free::Result<matter::MatterCensus> {
        Err(anyhow_free::StoreError("matter storage unavailable".into()))
    }
    /// Publish observed records and their calendar scope as one offline snapshot.
    fn publish_matter_census(
        &self,
        _records: &[matter::Record],
        _calendars: &std::collections::BTreeSet<String>,
    ) -> anyhow_free::Result<()> {
        Err(anyhow_free::StoreError("matter storage unavailable".into()))
    }
    /// Protective changes, newest creation sequence first. None selects the 20 most recent sets.
    /// Outbox rows are visible only to their creating subject.
    fn changes(
        &self,
        set_id: Option<&str>,
        subject: &str,
    ) -> anyhow_free::Result<Vec<ChangeRecord>>;

    /// Seal this set before taking the undo snapshot, subject to pending-item ownership.
    fn close_set(&self, set: &str, subject: &str, at: i64) -> anyhow_free::Result<()>;
    fn set_is_closed(&self, set: &str) -> anyhow_free::Result<bool>;
    fn insert_outbox(&self, record: &OutboxRecord) -> anyhow_free::Result<()>;
    /// Consume a valid mail edit token and insert its replacement in the same open set atomically.
    fn replace_pending_mail(
        &self,
        original: &str,
        token_hash: &[u8],
        now: i64,
        replacement: &OutboxRecord,
    ) -> anyhow_free::Result<()>;
    fn outbox(&self, id: &str) -> anyhow_free::Result<Option<OutboxRecord>>;
    fn list_outbox(
        &self,
        set_id: Option<&str>,
        subject: &str,
    ) -> anyhow_free::Result<Vec<OutboxRecord>>;
    /// Compare state, subject, hash and expiry in one committed transaction before submission.
    fn claim_outbox(
        &self,
        id: &str,
        subject: &str,
        token_hash: &[u8],
        now: i64,
        state: &str,
    ) -> anyhow_free::Result<bool>;
    /// Compare-and-set outcome; never replaces identity, content, subject or expiry.
    fn finish_outbox(
        &self,
        id: &str,
        expected: &str,
        state: &str,
        backend_id: Option<&str>,
        result: Option<&str>,
    ) -> anyhow_free::Result<()>;

    /// Persist private snapshots before any calendar mutation. Assign an id atomically;
    /// a reversal must reserve an applied, not-yet-reversed change. Hold `lock` throughout.
    fn begin_calendar(&self, _change: &calendar::CalendarChange) -> anyhow_free::Result<i64>;
    /// Finish an intent once, retaining queued/uncertain outcomes. Applied reversals mark
    /// the original undone in the same transaction. Never expose these private records.
    fn finish_calendar(&self, _change: &calendar::CalendarChange) -> anyhow_free::Result<()>;
    /// A matter intent may establish the outcome of a previously uncertain calendar write.
    fn confirm_matter_step(&self, change: &calendar::CalendarChange) -> anyhow_free::Result<()> {
        self.finish_calendar(change)
    }
    fn calendar_change(&self, _id: i64) -> anyhow_free::Result<Option<calendar::CalendarChange>>;
    /// All protective calendar records, including interrupted intents, in id order.
    fn calendar_changes(&self) -> anyhow_free::Result<Vec<calendar::CalendarChange>>;

    /// UTF-8 operational metadata; absent keys return None. Never store credentials here.
    fn get_setting(&self, key: &str) -> anyhow_free::Result<Option<String>>;
    /// Atomically insert or replace one value. Callers coordinate multi-step updates with `lock`.
    fn put_setting(&self, key: &str, value: &str) -> anyhow_free::Result<()>;

    fn verdict(&self, key: &MailKey) -> anyhow_free::Result<Option<Verdict>>;
    fn put_verdict(&self, v: &Verdict) -> anyhow_free::Result<()>;
    /// Unjudgeable verdicts, for `status`.
    fn unjudgeable(&self) -> anyhow_free::Result<Vec<Verdict>>;

    /// Write the intent. `reverses` names the executed move an undo is reversing.
    /// Atomically associate the latest already-published verdict for this key, if any,
    /// so later verdict publication cannot change the derived correction example.
    fn begin_move(
        &self,
        key: &MailKey,
        from: &str,
        to: &str,
        via: &str,
        at: i64,
        reverses: Option<i64>,
        set_id: Option<&str>,
        label: Option<&str>,
    ) -> anyhow_free::Result<i64>;
    /// Close an intent. One transaction: when `state` is `Executed` and the record has `reverses`, the reversed
    /// move's `undone_by` is set in the same write (so an undo can never be recorded half-way, and reconciliation
    /// of a reverse intent completes the link too).
    fn finish_move(&self, id: i64, state: MoveState) -> anyhow_free::Result<()>;
    /// A request refused before anything was attempted: one write of a terminal `Rejected` record, never an intent
    /// (an intent for a move that was not attempted could be reconciled into a fabricated execution).
    fn record_rejected(
        &self,
        key: &MailKey,
        from: &str,
        to: &str,
        via: &str,
        at: i64,
        set_id: Option<&str>,
        label: Option<&str>,
    ) -> anyhow_free::Result<i64>;
    fn open_intents(&self) -> anyhow_free::Result<Vec<MoveRecord>>;
    fn get_move(&self, id: i64) -> anyhow_free::Result<Option<MoveRecord>>;
    fn last_move(&self, key: &MailKey) -> anyhow_free::Result<Option<MoveRecord>>;
    fn recent_moves(&self, limit: usize) -> anyhow_free::Result<Vec<MoveRecord>>;

    /// "The person put this back": the rules answer `HandsOff` for it from now on.
    fn set_hands_off(&self, key: &MailKey, at: i64) -> anyhow_free::Result<()>;
    fn is_hands_off(&self, key: &MailKey) -> anyhow_free::Result<bool>;

    /// Up to `k` completed owner overrides, newest first: manual cli/mcp moves or their
    /// reversals of sync moves, joined to the verdict captured at intent creation.
    /// Missing/deleted verdicts yield no example; a move does not establish a new Kind.
    fn recent_corrections(&self, k: usize) -> anyhow_free::Result<Vec<Correction>>;

    /// Exclusive, non-reentrant lock shared by verdict publication, sync's act phase and MCP writes.
    /// Callers hold it through authorization, intent, mutation and verification. Held until the guard drops.
    fn mem_lock(&self) -> anyhow_free::Result<Box<dyn Send>> {
        Err(anyhow_free::StoreError(
            "memory delivery lock unavailable".into(),
        ))
    }
    fn lock(&self) -> anyhow_free::Result<Box<dyn Send>>;
}

/// Store errors without pulling `anyhow` into the contract crate.
pub mod anyhow_free {
    #[derive(Debug, thiserror::Error)]
    #[error("store: {0}")]
    pub struct StoreError(pub String);
    pub type Result<T> = std::result::Result<T, StoreError>;
}

pub trait Notify {
    /// Tell the person. Must never fail the caller.
    fn notify(&self, title: &str, body: &str);
}

/// What the configuration allows `sync` to do without asking (a standing authorization).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AutoMove {
    /// Business folders mail may be filed into.
    pub folders: Vec<String>,
    /// `content_class` values whose mail may be archived or filed. This scope always applies, also when the scorer
    /// is `Disabled`.
    pub classes: Vec<String>,
    /// Default true: standing authorization covers only seen mail. Explicitly false broadens that scope;
    /// unread optional reading still stays regardless of this setting.
    pub require_seen: bool,
    pub score_low: f32,
    pub score_high: f32,
}

impl Default for AutoMove {
    fn default() -> Self {
        Self {
            folders: vec![],
            classes: vec!["merchant_promotion".into()],
            require_seen: true,
            score_low: 0.3,
            score_high: 0.7,
        }
    }
}

pub mod calendar;
pub mod matter;
