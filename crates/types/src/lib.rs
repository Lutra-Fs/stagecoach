//! The contracts every other crate builds on.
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

#[derive(Debug, Clone, thiserror::Error)]
pub enum BackendError {
    /// Preserve successful rows and their order when only part of a header batch failed.
    #[error("partial header batch")]
    PartialHeaders(HeaderResults),
    /// The service is unreachable or refuses us (network, auth, rate limit). Stop the run; blame no mail.
    #[error("mail service failure: {0}")]
    Service(String),
    /// This one mail or folder is gone; refresh its location.
    #[error("not found: {0}")]
    NotFound(String),
    /// This one mail exists but the backend cannot read it (size or structure limits).
    /// Retrying soon will not help: classify it as unjudgeable and back off.
    #[error("{0}")]
    Unreadable(String),
    #[error("{0}")]
    Other(String),
}

#[derive(Clone)]
pub struct HeaderResults(pub Vec<Result<Message, BackendError>>);
impl std::fmt::Debug for HeaderResults {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeaderResults")
            .field("count", &self.0.len())
            .finish()
    }
}
impl HeaderResults {
    pub fn collect(
        mut rows: Vec<Result<Message, BackendError>>,
    ) -> Result<Vec<Message>, BackendError> {
        for m in rows.iter_mut().flatten() {
            m.body_text.clear();
            m.attachments.clear();
        }
        if rows.len() > 1 && rows.iter().any(Result::is_err) {
            return Err(BackendError::PartialHeaders(Self(rows)));
        }
        rows.into_iter().collect()
    }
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
    fn read_batch(&self, locations: &[Location]) -> Vec<Result<Message, BackendError>> {
        locations.iter().map(|at| self.read(at)).collect()
    }
    fn read_headers_batch(
        &self,
        folder: &str,
        locs: &[Location],
    ) -> Result<Vec<Message>, BackendError> {
        if locs.iter().any(|at| at.folder != folder) {
            return Err(BackendError::Other("mixed header batch".into()));
        }
        HeaderResults::collect(self.read_batch(locs))
    }
    fn find_envelope(&self, folder: &str, key: &MailKey) -> Result<Option<Envelope>, BackendError> {
        let mut rows = self
            .list(folder, usize::MAX)?
            .into_iter()
            .filter(|e| &e.key == key);
        let first = rows.next();
        if rows.next().is_some() {
            return Err(BackendError::Other(
                "multiple messages have this MailKey".into(),
            ));
        }
        Ok(first)
    }
    fn move_mails(&self, from: &str, ids: &[String], to: &str) -> Result<(), BackendError> {
        for id in ids {
            self.move_mail(
                &Location {
                    folder: from.into(),
                    id: id.clone(),
                },
                to,
            )?;
        }
        Ok(())
    }
    /// Where is this mail inside `folder`, if it is there?
    fn find(&self, folder: &str, key: &MailKey) -> Result<Option<Location>, BackendError>;
    /// Move one mail. Success means the backend accepted it; callers verify with `find`.
    fn move_mail(&self, at: &Location, to_folder: &str) -> Result<(), BackendError>;
    fn folders(&self) -> Result<Vec<String>, BackendError>;
    fn is_trash(&self, folder: &str) -> bool {
        folder.eq_ignore_ascii_case(TRASH)
    }
    /// Search one folder with structured terms such as `from alice and subject report`.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventChangeKind {
    Create,
    Reschedule,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailEventCandidate {
    pub title: String,
    pub start: String,
    pub end: Option<String>,
    pub location: Option<String>,
    pub confirmed: bool,
    pub has_attendees: bool,
    pub change_kind: EventChangeKind,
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
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        events: Vec<MailEventCandidate>,
        /// At least one attachment could not be read. Such a mail is never auto-moved.
        attachment_unread: bool,
    },
    /// The mail could not be judged: the model answered but the answer was unusable twice, the
    /// mail exceeded the model's context limit, or the backend could not read it
    /// (`BackendError::Unreadable`, recorded by sync without asking the model). Retried only
    /// after `retry_after`.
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
    /// The mail itself could not be judged: invalid model output twice, or a mail that exceeds
    /// the model's context limit. Becomes an `Unjudgeable` verdict (as does a mail the backend
    /// reports `Unreadable`, which sync records on its own).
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

pub trait Judge {
    fn judge(&self, mail: &Message, examples: &[Correction]) -> Result<VerdictBody, JudgeError>;
    /// A cascade can return its first layer's calibration with the verdict.
    fn judge_with_score(
        &self,
        mail: &Message,
        examples: &[Correction],
    ) -> Result<(VerdictBody, Option<f32>), JudgeError> {
        self.judge(mail, examples).map(|body| (body, None))
    }
    /// Results follow input order. A fatal error may terminate the result prefix.
    fn judge_batch(
        &self,
        items: &[(&Message, &[Correction])],
    ) -> Vec<Result<(VerdictBody, Option<f32>), JudgeError>> {
        let mut results = Vec::new();
        for (message, examples) in items {
            let result = self.judge_with_score(message, examples);
            let stop = matches!(
                result,
                Err(JudgeError::Service(_) | JudgeError::Configuration(_))
            );
            results.push(result);
            if stop {
                break;
            }
        }
        results
    }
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
    /// Results follow input order.
    fn score_batch(&self, items: &[&Message]) -> Vec<Score> {
        items.iter().map(|mail| self.score(mail)).collect()
    }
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
    /// An event candidate from this mail waits for the person's review; nothing files it by hand's proxy.
    EventReview,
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
    /// "sync", "watch", "mcp", "cli": who asked.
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
    pub kind: OutboxKind,
    pub state: OutboxState,
    pub payload: String,
    pub backend_id: Option<String>,
    pub token_hash: Option<Vec<u8>>,
    pub expires: i64,
    pub result: Option<String>,
    pub at: i64,
}

/// Narrow view of a pending confirmation row, excluding private payload and token material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOutbox {
    pub id: String,
    pub set_id: String,
    pub expires: i64,
}

/// Narrow move-settlement summary for one change set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SetMoveStatus {
    pub has_intent_move: bool,
    pub has_unverified_move: bool,
}

/// Minimal move fields needed to compose a change-set label without loading full records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveLabelRow {
    pub id: i64,
    pub key: MailKey,
    pub to: String,
    pub state: MoveState,
    pub reverses: Option<i64>,
    pub label: Option<String>,
}

/// Minimal visible calendar fields needed to compose a change-set label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarLabelRow {
    pub operation: String,
    pub title: String,
    pub is_todo: bool,
    pub rejected: bool,
    pub is_applied: bool,
}

/// Minimal newest-outbox fields needed to compose a change-set label for outbox-only sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxLabelRow {
    pub kind: OutboxKind,
    pub state: OutboxState,
    pub expires: i64,
    pub payload: String,
}

/// Minimal set content needed to build a recent-set label.
/// Precedence matches `set_label`: moves win over visible calendar changes, which win over outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecentSetLabelData {
    Moves(Vec<MoveLabelRow>),
    Calendar(Vec<CalendarLabelRow>),
    Outbox(OutboxLabelRow),
    Empty,
}

/// Lightweight summary of one recent change set for listing recent sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentSetSummary {
    pub set_id: String,
    pub at: Option<i64>,
    pub is_closed: bool,
    pub label_data: RecentSetLabelData,
}

mod change;
pub use change::{ChangeRecord, OutboxKind, OutboxState};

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

/// Named identity and provenance shared by begun and rejected mail moves.
#[derive(Debug, Clone, Copy)]
pub struct MoveIntent<'a> {
    pub key: &'a MailKey,
    pub from: &'a str,
    pub to: &'a str,
    pub via: &'a str,
    pub at: i64,
    pub set_id: Option<&'a str>,
    pub label: Option<&'a str>,
}

/// One wave item to persist atomically under the operation lock.
#[derive(Debug, Clone, Copy)]
pub struct JudgmentWaveItem<'a> {
    /// Verdict previously observed before reading or classifying this mail.
    /// If the store's latest verdict differs, this item is skipped and its
    /// winning verdict is returned to the caller while non-conflicting items
    /// commit atomically.
    pub expected_verdict: Option<&'a Verdict>,
    pub verdict: &'a Verdict,
    /// Score-only retries update `verdicts` without touching `deferred_matter_mails`
    /// or `EVENT_REVIEWS`.
    pub retry: bool,
    /// Optional message to queue in `deferred_matter_mails` when `!retry` and
    /// `verdict.body` is `VerdictBody::Judged`.
    pub input: Option<&'a Message>,
    /// Fresh event reviews for `verdict.key` when `!retry` (replaces any prior reviews
    /// for this key; ignored when `retry` is true).
    pub reviews: &'a [mail_event::EventReview],
}

/// A conflicting item skipped by [`Store::publish_judgment_wave`].
#[derive(Debug, Clone, PartialEq)]
pub struct WaveConflict {
    /// Zero-based index into the `items` slice passed to `publish_judgment_wave`.
    pub index: usize,
    /// The store's current verdict that won the race (or `None` if absent).
    pub winner: Option<Verdict>,
}

pub type MatterInput = (Message, Verdict);
pub type MatterInputs<'a> = Box<dyn Iterator<Item = anyhow_free::Result<MatterInput>> + 'a>;

/// Local observations, queued matter inputs and protective history.
pub trait Store {
    fn matter_deliveries(&self) -> anyhow_free::Result<Vec<matter::Delivery>>;
    fn claim_matter_delivery(&self, id: &str, space: &str) -> anyhow_free::Result<bool>;
    fn finish_matter_delivery(
        &self,
        delivery: &matter::Delivery,
        space: &str,
        pointer: &str,
    ) -> anyhow_free::Result<()>;
    fn publish_matter_mail(&self, mail: &Message, verdict: &Verdict) -> anyhow_free::Result<()> {
        self.publish_judgment(verdict, Some(mail))
    }
    fn publish_judgment(
        &self,
        verdict: &Verdict,
        input: Option<&Message>,
    ) -> anyhow_free::Result<()>;
    /// Validate concurrency per item, persist all non-conflicting verdicts and deferred
    /// matter inputs, and update `EVENT_REVIEWS` for a sync wave. Conflicting items are
    /// skipped and returned with their winning verdicts. Callers hold the operation lock.
    fn publish_judgment_wave(
        &self,
        items: &[JudgmentWaveItem<'_>],
    ) -> anyhow_free::Result<Vec<WaveConflict>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let mut conflicts = Vec::new();
        let mut published_reviews: std::collections::HashMap<&MailKey, &[mail_event::EventReview]> =
            std::collections::HashMap::new();
        for (index, item) in items.iter().enumerate() {
            let current = self.verdict(&item.verdict.key)?;
            if current.as_ref() != item.expected_verdict {
                conflicts.push(WaveConflict {
                    index,
                    winner: current,
                });
                continue;
            }
            if item.retry {
                self.put_verdict(item.verdict)?;
            } else {
                self.publish_judgment(item.verdict, item.input)?;
                published_reviews.insert(&item.verdict.key, item.reviews);
            }
        }
        if !published_reviews.is_empty() {
            let mut reviews: Vec<mail_event::EventReview> = self
                .get_setting(mail_event::EVENT_REVIEWS)?
                .map(|raw| {
                    serde_json::from_str(&raw).map_err(|e| anyhow_free::StoreError(e.to_string()))
                })
                .transpose()?
                .unwrap_or_default();
            let before = reviews.len();
            reviews.retain(|r| !published_reviews.contains_key(&r.key));
            let mut added = false;
            for item_reviews in published_reviews.values() {
                if !item_reviews.is_empty() {
                    added = true;
                    reviews.extend(item_reviews.iter().cloned());
                }
            }
            if reviews.len() != before || added {
                reviews.sort_by_key(|r| (r.recorded_at, r.key.clone(), r.event_index));
                let encoded = serde_json::to_string(&reviews)
                    .map_err(|e| anyhow_free::StoreError(e.to_string()))?;
                self.put_setting(mail_event::EVENT_REVIEWS, &encoded)?;
            }
        }
        Ok(conflicts)
    }
    fn matter_mail_location(&self, key: &MailKey) -> anyhow_free::Result<Option<MoveRecord>>;
    /// Latest non-rejected move for each key in `keys`.
    fn matter_mail_locations(
        &self,
        keys: &[MailKey],
    ) -> anyhow_free::Result<std::collections::HashMap<MailKey, MoveRecord>> {
        let mut out = std::collections::HashMap::new();
        for key in keys {
            if !out.contains_key(key) {
                if let Some(record) = self.matter_mail_location(key)? {
                    out.insert(key.clone(), record);
                }
            }
        }
        Ok(out)
    }
    fn matter_inputs(&self) -> anyhow_free::Result<Vec<MatterInput>>;
    /// Iterate in journal order under the caller's operation lock. Release the
    /// database connection between items so intake can commit each outcome.
    fn pending_matter_inputs(&self) -> anyhow_free::Result<MatterInputs<'_>> {
        Ok(Box::new(self.matter_inputs()?.into_iter().map(Ok)))
    }
    fn sent_header(&self, key: &MailKey) -> anyhow_free::Result<Option<Message>>;
    fn cache_sent_header(&self, header: &Message) -> anyhow_free::Result<()>;
    fn cache_sent_headers(&self, headers: &[Message]) -> anyhow_free::Result<()> {
        for header in headers {
            self.cache_sent_header(header)?;
        }
        Ok(())
    }
    fn has_sent_receipt(&self, uid: &str, key: &MailKey) -> anyhow_free::Result<bool>;
    fn finish_matter_mail(&self, key: &MailKey) -> anyhow_free::Result<()>;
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
        uid: &str,
        record: Option<&matter::Record>,
        change: &calendar::CalendarChange,
        settled: &[i64],
    ) -> anyhow_free::Result<calendar::CalendarChange>;
    fn matters(&self) -> anyhow_free::Result<Vec<matter::Record>>;
    fn matter(&self, uid: &str) -> anyhow_free::Result<Option<matter::Record>> {
        Ok(self.matters()?.into_iter().find(|r| r.matter.uid == uid))
    }
    fn matter_census(&self) -> anyhow_free::Result<matter::MatterCensus>;
    /// The calendars the published census observed, by name, without its records.
    fn matter_calendars(&self) -> anyhow_free::Result<std::collections::BTreeSet<String>> {
        Ok(self.matter_census()?.calendars)
    }
    /// Records bound to one to-do, whatever their calendar. A binding recovered by
    /// Stagecoach-ID keeps the matter's own uid, so the to-do uid is not always a matter uid.
    fn matters_for_todo(&self, todo_uid: &str) -> anyhow_free::Result<Vec<matter::Record>> {
        Ok(self
            .matters()?
            .into_iter()
            .filter(|r| r.todo_uid() == todo_uid)
            .collect())
    }
    /// The matter carrying this mail as linked evidence, if any, whatever its state.
    fn matter_for_mail(&self, key: &MailKey) -> anyhow_free::Result<Option<String>> {
        Ok(self
            .matters()?
            .into_iter()
            .find(|r| r.matter.mails.iter().any(|m| &m.key == key))
            .map(|r| r.matter.uid))
    }
    /// Every matter carrying any of these keys, as (uid, state).
    fn matters_with_keys(
        &self,
        keys: &[matter::MatterKey],
    ) -> anyhow_free::Result<Vec<(String, matter::State)>> {
        Ok(self
            .matters()?
            .into_iter()
            .filter(|r| r.matter.keys.iter().any(|k| keys.contains(k)))
            .map(|r| (r.matter.uid, r.matter.state))
            .collect())
    }
    /// Whether Stagecoach created a to-do with one of these uids and that create stands
    /// (applied, not undone, not rejected): mail of that thread may still be adopted by it.
    fn has_verified_todo_create(&self, uids: &[String]) -> anyhow_free::Result<bool> {
        Ok(self.matter_history_calendar_changes(&[])?.iter().any(|c| {
            c.operation == "create"
                && !c.rejected
                && c.undone_by.is_none()
                && c.proposed.as_ref().is_some_and(|p| p.event.component == calendar::Component::Todo)
                && matches!(&c.mutation, Some(calendar::CalendarMutation::Applied { event: Some(event), .. }) if uids.contains(&event.uid))
        }))
    }
    /// Publish observed records and their calendar scope as one offline snapshot.
    fn publish_matter_census(
        &self,
        records: &[matter::Record],
        calendars: &std::collections::BTreeSet<String>,
    ) -> anyhow_free::Result<()>;
    /// Protective changes, newest creation sequence first. None selects the 20 most recent sets.
    /// Outbox rows are visible only to their creating subject.
    fn changes(
        &self,
        set_id: Option<&str>,
        subject: &str,
    ) -> anyhow_free::Result<Vec<ChangeRecord>>;
    /// Pending, unexpired outbox rows in open sets for this subject, oldest creation sequence first.
    fn pending_outbox(
        &self,
        set_id: Option<&str>,
        subject: &str,
        now: i64,
    ) -> anyhow_free::Result<Vec<PendingOutbox>> {
        let mut outbox: Vec<_> = self
            .changes(set_id, subject)?
            .into_iter()
            .filter_map(|row| match row {
                ChangeRecord::Outbox(r) => Some(r),
                _ => None,
            })
            .collect();
        outbox.reverse();
        let mut closed = std::collections::HashMap::new();
        let mut pending = Vec::new();
        for row in outbox
            .into_iter()
            .filter(|r| r.state == OutboxState::Pending && r.expires > now)
        {
            let is_closed = match closed.entry(row.set_id.clone()) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    *entry.insert(self.set_is_closed(&row.set_id)?)
                }
            };
            if !is_closed {
                pending.push(PendingOutbox {
                    id: row.id,
                    set_id: row.set_id,
                    expires: row.expires,
                });
            }
        }
        Ok(pending)
    }
    /// Whether one change set currently contains any `Intent` or `Unverified` mail moves.
    fn set_move_status(&self, set_id: &str) -> anyhow_free::Result<SetMoveStatus> {
        let mut status = SetMoveStatus::default();
        for row in self.changes(Some(set_id), "")? {
            if let ChangeRecord::Move(m) = row {
                match m.state {
                    MoveState::Intent => status.has_intent_move = true,
                    MoveState::Unverified => status.has_unverified_move = true,
                    _ => {}
                }
            }
        }
        Ok(status)
    }
    /// Lightweight summaries for the 20 most recent sets, newest creation sequence first.
    /// Outbox rows are visible only to their creating subject.
    fn recent_set_summaries(&self, subject: &str) -> anyhow_free::Result<Vec<RecentSetSummary>> {
        struct Acc {
            set_id: String,
            at: Option<i64>,
            moves: Vec<MoveLabelRow>,
            calendar: Vec<calendar::CalendarChange>,
            outbox: Option<OutboxLabelRow>,
        }
        let mut sets: Vec<Acc> = Vec::new();
        for row in self.changes(None, subject)? {
            let (id, at) = match &row {
                ChangeRecord::Move(m) => (m.set_id.as_deref(), Some(m.at)),
                ChangeRecord::Calendar(c) => (c.set_id.as_deref(), c.at),
                ChangeRecord::Outbox(r) => (Some(r.set_id.as_str()), Some(r.at)),
            };
            let Some(id) = id else {
                continue;
            };
            let entry = if let Some(entry) = sets.iter_mut().find(|s| s.set_id == id) {
                entry.at = entry.at.max(at);
                entry
            } else if sets.len() < 20 {
                sets.push(Acc {
                    set_id: id.to_owned(),
                    at,
                    moves: Vec::new(),
                    calendar: Vec::new(),
                    outbox: None,
                });
                sets.last_mut().unwrap()
            } else {
                continue;
            };
            match row {
                ChangeRecord::Move(m) => entry.moves.push(MoveLabelRow {
                    id: m.id,
                    key: m.key,
                    to: m.to,
                    state: m.state,
                    reverses: m.reverses,
                    label: m.label,
                }),
                ChangeRecord::Calendar(c) => entry.calendar.push(c),
                ChangeRecord::Outbox(r) => {
                    if entry.outbox.is_none() {
                        entry.outbox = Some(OutboxLabelRow {
                            kind: r.kind,
                            state: r.state,
                            expires: r.expires,
                            payload: r.payload,
                        });
                    }
                }
            }
        }
        let mut out = Vec::with_capacity(sets.len());
        for mut acc in sets {
            let is_closed = self.set_is_closed(&acc.set_id)?;
            let label_data = if !acc.moves.is_empty() {
                acc.moves.sort_by_key(|m| m.id);
                RecentSetLabelData::Moves(acc.moves)
            } else {
                let claimed: std::collections::HashSet<i64> = acc
                    .calendar
                    .iter()
                    .filter_map(|c| match &c.undo {
                        Some(calendar::CalendarUndo::Matter { steps, .. }) => Some(steps),
                        _ => None,
                    })
                    .flatten()
                    .copied()
                    .collect();
                let visible_calendar: Vec<CalendarLabelRow> = acc
                    .calendar
                    .into_iter()
                    .filter(|c| {
                        let is_applied = !c.rejected
                            && matches!(
                                c.mutation,
                                Some(calendar::CalendarMutation::Applied { .. })
                            );
                        !(c.matter_edit && claimed.contains(&c.id) && is_applied)
                    })
                    .map(|c| {
                        let snap = c.proposed.as_ref().or(c.before.as_ref());
                        let title = snap
                            .map(|s| s.event.title.clone())
                            .or_else(|| match &c.mutation {
                                Some(calendar::CalendarMutation::Applied {
                                    event: Some(e),
                                    ..
                                }) => Some(e.title.clone()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        let is_todo =
                            snap.is_some_and(|s| s.event.component == calendar::Component::Todo);
                        let is_applied =
                            matches!(c.mutation, Some(calendar::CalendarMutation::Applied { .. }));
                        CalendarLabelRow {
                            operation: c.operation,
                            title,
                            is_todo,
                            rejected: c.rejected,
                            is_applied,
                        }
                    })
                    .collect();
                if !visible_calendar.is_empty() {
                    RecentSetLabelData::Calendar(visible_calendar)
                } else if let Some(o) = acc.outbox {
                    RecentSetLabelData::Outbox(o)
                } else {
                    RecentSetLabelData::Empty
                }
            };
            out.push(RecentSetSummary {
                set_id: acc.set_id,
                at: acc.at,
                is_closed,
                label_data,
            });
        }
        Ok(out)
    }

    /// Seal this set before undo only if every outbox item is visible to this subject.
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
        state: OutboxState,
    ) -> anyhow_free::Result<bool>;
    /// Compare-and-set outcome; never replaces identity, content, subject or expiry.
    fn finish_outbox(
        &self,
        id: &str,
        expected: OutboxState,
        state: OutboxState,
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
    fn confirm_matter_step(&self, change: &calendar::CalendarChange) -> anyhow_free::Result<()>;
    fn calendar_change(&self, _id: i64) -> anyhow_free::Result<Option<calendar::CalendarChange>>;
    /// All protective calendar records, including interrupted intents, in id order.
    fn calendar_changes(&self) -> anyhow_free::Result<Vec<calendar::CalendarChange>>;
    /// Calendar records that are not rejected and not yet `Applied`, in id order.
    /// Includes interrupted intents (`finished = 0`), `Queued`, and `Unconfirmed` writes.
    fn pending_calendar_changes(&self) -> anyhow_free::Result<Vec<calendar::CalendarChange>> {
        Ok(self
            .calendar_changes()?
            .into_iter()
            .filter(|c| {
                !c.rejected
                    && !matches!(c.mutation, Some(calendar::CalendarMutation::Applied { .. }))
            })
            .collect())
    }
    /// Non-reversing calendar records in `set_id` with `id > after_id`, in id order.
    fn calendar_changes_in_set_after(
        &self,
        set_id: &str,
        after_id: i64,
    ) -> anyhow_free::Result<Vec<calendar::CalendarChange>> {
        Ok(self
            .calendar_changes()?
            .into_iter()
            .filter(|c| {
                c.set_id.as_deref() == Some(set_id) && c.id > after_id && c.reverses.is_none()
            })
            .collect())
    }
    /// Newest non-rejected `create` record for `(calendar, uid)`, if any.
    fn latest_calendar_create(
        &self,
        calendar: &str,
        uid: &str,
    ) -> anyhow_free::Result<Option<calendar::CalendarChange>> {
        Ok(self.calendar_changes()?.into_iter().rev().find(|r| {
            r.operation == "create"
                && !r.rejected
                && r.calendar == calendar
                && r.proposed.as_ref().is_some_and(|p| p.event.uid == uid)
        }))
    }
    /// Calendar records matching any primary-key id in `ids`, in id order.
    fn calendar_changes_by_ids(
        &self,
        ids: &[i64],
    ) -> anyhow_free::Result<Vec<calendar::CalendarChange>> {
        let mut unique: Vec<i64> = ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let mut out = Vec::with_capacity(unique.len());
        for id in unique {
            if let Some(change) = self.calendar_change(id)? {
                out.push(change);
            }
        }
        Ok(out)
    }
    /// Non-rejected calendar records carrying `transfer_matter`, in id order.
    fn transfer_calendar_changes(&self) -> anyhow_free::Result<Vec<calendar::CalendarChange>> {
        Ok(self
            .calendar_changes()?
            .into_iter()
            .filter(|c| c.transfer_matter.is_some() && !c.rejected)
            .collect())
    }
    /// Subset of `step_ids` referenced by any `CalendarUndo::Matter { steps, .. }` record.
    fn committed_matter_step_ids(
        &self,
        step_ids: &[i64],
    ) -> anyhow_free::Result<std::collections::BTreeSet<i64>> {
        if step_ids.is_empty() {
            return Ok(std::collections::BTreeSet::new());
        }
        let wanted: std::collections::BTreeSet<i64> = step_ids.iter().copied().collect();
        Ok(self
            .calendar_changes()?
            .into_iter()
            .filter_map(|c| match c.undo {
                Some(calendar::CalendarUndo::Matter { steps, .. }) => Some(steps),
                _ => None,
            })
            .flatten()
            .filter(|id| wanted.contains(id))
            .collect())
    }
    /// Subset of `ids` whose `undone_by` field is set.
    fn reversed_calendar_change_ids(
        &self,
        ids: &[i64],
    ) -> anyhow_free::Result<std::collections::BTreeSet<i64>> {
        let mut out = std::collections::BTreeSet::new();
        for &id in ids {
            if self
                .calendar_change(id)?
                .is_some_and(|c| c.undone_by.is_some())
            {
                out.insert(id);
            }
        }
        Ok(out)
    }

    /// Calendar records needed by matter census in one pass: pending writes, non-rejected
    /// transfer rows, non-rejected `Todo` creates, and non-rejected, non-undone applied `Todo`
    /// updates matching `revisions`, in id order.
    fn matter_history_calendar_changes(
        &self,
        revisions: &[calendar::TodoRevision],
    ) -> anyhow_free::Result<Vec<calendar::CalendarChange>> {
        let wanted: std::collections::HashSet<&calendar::TodoRevision> = revisions.iter().collect();
        Ok(self
            .calendar_changes()?
            .into_iter()
            .filter(|c| {
                if c.rejected {
                    return false;
                }
                let is_pending =
                    !matches!(c.mutation, Some(calendar::CalendarMutation::Applied { .. }));
                let is_transfer = c.transfer_matter.is_some();
                let is_todo_create = c.operation == "create"
                    && c.proposed
                        .as_ref()
                        .is_some_and(|p| p.event.component == calendar::Component::Todo);
                let is_matching_update = !wanted.is_empty()
                    && c.undone_by.is_none()
                    && c.operation == "update"
                    && matches!(
                        &c.mutation,
                        Some(calendar::CalendarMutation::Applied {
                            event: Some(after),
                            ..
                        }) if after.component == calendar::Component::Todo
                            && after.revision.as_ref().is_some_and(|rev| {
                                wanted.contains(&calendar::TodoRevision {
                                    uid: after.uid.clone(),
                                    calendar: after.calendar.clone(),
                                    id: after.id.clone(),
                                    revision: rev.clone(),
                                })
                            })
                    );
                is_pending || is_transfer || is_todo_create || is_matching_update
            })
            .collect())
    }

    /// UTF-8 operational metadata; absent keys return None. Never store credentials here.
    fn get_setting(&self, key: &str) -> anyhow_free::Result<Option<String>>;
    /// Atomically insert or replace one value. Callers coordinate multi-step updates with `lock`.
    fn put_setting(&self, key: &str, value: &str) -> anyhow_free::Result<()>;

    fn verdict(&self, key: &MailKey) -> anyhow_free::Result<Option<Verdict>>;
    /// Latest verdict per key for `keys`; absent keys are omitted.
    fn verdicts(
        &self,
        keys: &[MailKey],
    ) -> anyhow_free::Result<std::collections::HashMap<MailKey, Verdict>> {
        if keys.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let mut out = std::collections::HashMap::new();
        let mut seen = std::collections::HashSet::with_capacity(keys.len());
        for key in keys {
            if seen.insert(key) {
                if let Some(v) = self.verdict(key)? {
                    out.insert(key.clone(), v);
                }
            }
        }
        Ok(out)
    }
    fn put_verdict(&self, v: &Verdict) -> anyhow_free::Result<()>;
    /// Unjudgeable verdicts, for `status`.
    fn unjudgeable(&self) -> anyhow_free::Result<Vec<Verdict>>;

    /// Write the intent. `reverses` names the executed move an undo is reversing.
    /// Atomically associate the latest already-published verdict for this key, if any,
    /// so later verdict publication cannot change the derived correction example.
    fn begin_move(&self, intent: MoveIntent<'_>, reverses: Option<i64>)
        -> anyhow_free::Result<i64>;
    /// Write a batch of move intents in order, returning their assigned move IDs.
    fn begin_moves(
        &self,
        intents: &[(MoveIntent<'_>, Option<i64>)],
    ) -> anyhow_free::Result<Vec<i64>> {
        let mut ids = Vec::with_capacity(intents.len());
        for &(intent, reverses) in intents {
            ids.push(self.begin_move(intent, reverses)?);
        }
        Ok(ids)
    }
    /// Close an intent. One transaction: when `state` is `Executed` and the record has `reverses`, the reversed
    /// move's `undone_by` is set in the same write (so an undo can never be recorded half-way, and reconciliation
    /// of a reverse intent completes the link too).
    fn finish_move(&self, id: i64, state: MoveState) -> anyhow_free::Result<()>;
    /// Close a batch of move intents atomically.
    fn finish_moves(&self, finishes: &[(i64, MoveState)]) -> anyhow_free::Result<()> {
        for &(id, state) in finishes {
            self.finish_move(id, state)?;
        }
        Ok(())
    }
    /// A request refused before anything was attempted: one write of a terminal `Rejected` record, never an intent
    /// (an intent for a move that was not attempted could be reconciled into a fabricated execution).
    fn record_rejected(&self, intent: MoveIntent<'_>) -> anyhow_free::Result<i64>;
    /// Record a batch of terminal `Rejected` moves in order, returning their assigned move IDs.
    fn record_rejected_batch(&self, intents: &[MoveIntent<'_>]) -> anyhow_free::Result<Vec<i64>> {
        let mut ids = Vec::with_capacity(intents.len());
        for &intent in intents {
            ids.push(self.record_rejected(intent)?);
        }
        Ok(ids)
    }
    fn open_intents(&self) -> anyhow_free::Result<Vec<MoveRecord>>;
    fn get_move(&self, id: i64) -> anyhow_free::Result<Option<MoveRecord>>;
    fn last_move(&self, key: &MailKey) -> anyhow_free::Result<Option<MoveRecord>>;
    fn recent_moves(&self, limit: usize) -> anyhow_free::Result<Vec<MoveRecord>>;

    /// "The person put this back": the rules answer `HandsOff` for it from now on.
    fn set_hands_off(&self, key: &MailKey, at: i64) -> anyhow_free::Result<()>;
    /// Mark a batch of keys hands-off atomically.
    fn set_hands_off_batch(&self, keys: &[&MailKey], at: i64) -> anyhow_free::Result<()> {
        for key in keys {
            self.set_hands_off(key, at)?;
        }
        Ok(())
    }
    fn is_hands_off(&self, key: &MailKey) -> anyhow_free::Result<bool>;
    /// Subset of `keys` currently marked hands-off.
    fn hands_off_keys(
        &self,
        keys: &[MailKey],
    ) -> anyhow_free::Result<std::collections::HashSet<MailKey>> {
        if keys.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        let mut out = std::collections::HashSet::new();
        let mut seen = std::collections::HashSet::with_capacity(keys.len());
        for key in keys {
            if seen.insert(key) && self.is_hands_off(key)? {
                out.insert(key.clone());
            }
        }
        Ok(out)
    }

    /// Up to `k` completed owner overrides, newest first: manual cli/mcp moves or their
    /// reversals of sync moves, joined to the verdict captured at intent creation.
    /// Missing/deleted verdicts yield no example; a move does not establish a new Kind.
    fn recent_corrections(&self, k: usize) -> anyhow_free::Result<Vec<Correction>>;

    /// Exclusive lock for matter delivery (the memory flush): one process at a time claims and
    /// finishes queued deliveries. Separate from the operation lock; it never stands in for it.
    fn mem_lock(&self) -> anyhow_free::Result<Box<dyn Send>>;
    /// The operation lock: exclusive, non-reentrant, shared by verdict publication, sync's act
    /// phase and MCP writes. Callers hold it through authorization, intent, mutation and
    /// verification. Held until the guard drops; take it as an `OpLockGuard` to bind the store.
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

/// What the configuration allows `sync` and `watch` to do without asking (a standing authorization).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AutoMove {
    #[serde(default)]
    pub allow_trash: bool,
    pub allow_unread_attachments_for_folders: Vec<String>,
    /// Business folders mail may be filed into.
    pub folders: Vec<String>,
    /// `content_class` values whose mail may be archived or filed. This scope always applies, also when the scorer
    /// is `Disabled`.
    pub classes: Vec<String>,
    /// Default true: the standing authorization covers only seen mail, and unread optional
    /// reading stays put. Explicitly false broadens the scope to unread mail of the configured
    /// classes as well, optional reading included.
    pub require_seen: bool,
    pub score_low: f32,
    pub score_high: f32,
}

impl Default for AutoMove {
    fn default() -> Self {
        Self {
            folders: vec![],
            classes: vec!["merchant_promotion".into()],
            allow_trash: false,
            allow_unread_attachments_for_folders: vec![],
            require_seen: true,
            score_low: 0.3,
            score_high: 0.7,
        }
    }
}

pub mod calendar;
pub mod mail_event;
pub mod matter;
pub mod secret;
