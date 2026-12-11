//! Durable, single-use confirmations shared by mail and calendar writes.
use crate::calendar::{calendar_error, public_change, CalendarChangeOutput};
use crate::registry::{FunctionError, ItemState, OutboxKind, PendingOutput};
use rand::{rngs::OsRng, RngCore};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stagecoach_journal::calendar::{self as writes, Write, WriteIntent};
use stagecoach_types::{calendar::CalendarBackend, OpLockGuard, OutboxState};
use stagecoach_types::{MailBackend, MailComposition, OutboxRecord, SavedDraft, Store};

pub(crate) fn write_direct(
    backend: &dyn CalendarBackend,
    guard: &OpLockGuard<'_>,
    write: Write,
    set_id: &str,
) -> Result<CalendarChangeOutput, FunctionError> {
    execute_calendar(
        backend,
        guard,
        write,
        WriteIntent::Direct {
            set_id: Some(set_id),
        },
    )
}

// Only this module can choose an authorized intent after claiming the sealed proposal.
#[expect(
    clippy::disallowed_methods,
    reason = "The MCP boundary for journal calendar writes"
)]
fn execute_calendar(
    backend: &dyn CalendarBackend,
    guard: &OpLockGuard<'_>,
    write: Write,
    intent: WriteIntent<'_>,
) -> Result<CalendarChangeOutput, FunctionError> {
    writes::execute_locked(backend, guard, write, intent)
        .map_err(calendar_error)
        .map(public_change)
}

pub fn new_id() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn db<T, E>(r: Result<T, E>) -> Result<T, FunctionError> {
    r.map_err(|_| FunctionError::OperationFailed)
}
/// Map a store error whose message the caller must see (a refusal with a reason).
fn db_said(r: stagecoach_types::anyhow_free::Result<()>) -> Result<(), FunctionError> {
    r.map_err(|e| {
        let said = e.to_string();
        // The store's own words name the action ("… was undone; prepare the item again in a
        // new set"); the caller must see them, not a generic failure.
        FunctionError::WriteRefused(said.trim_start_matches("store: ").into())
    })
}
fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MailDraft {
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub subject: String,
    pub body: String,
    pub reply_key: Option<String>,
    pub reply_folder: Option<String>,
}
impl MailDraft {
    pub fn validate(&self) -> Result<(), FunctionError> {
        if self.to.trim().is_empty()
            || self.to.contains(['\r', '\n', '\0'])
            || self.subject.contains(['\r', '\n', '\0'])
            || self.body.contains('\0')
            || self.body.len() > 65536
            || self.subject.len() > 998
            || self.to.len() > 998
            || self.reply_key.is_some() != self.reply_folder.is_some()
            || self.reply_key.as_ref().is_some_and(|s| s.trim().is_empty())
            || self
                .reply_folder
                .as_ref()
                .is_some_and(|s| s.trim().is_empty())
        {
            return Err(FunctionError::InvalidArguments);
        }
        Ok(())
    }
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplyInput {
    pub pending_id: String,
    pub action: ApplyAction,
    pub card_token: String,
    pub body: Option<String>,
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApplyAction {
    Confirm,
    Discard,
    Edit,
}

impl From<&MailDraft> for MailComposition {
    fn from(d: &MailDraft) -> Self {
        Self {
            to: d.to.clone(),
            subject: d.subject.clone(),
            body: d.body.clone(),
            reply_key: d.reply_key.clone(),
            reply_folder: d.reply_folder.clone(),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
#[expect(
    clippy::large_enum_variant,
    reason = "One prepared action is consumed per request; extra heap indirection has no established benefit."
)]
pub(crate) enum PendingAction {
    Mail(MailDraft),
    Calendar(CalendarConfirmation),
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarConfirmation {
    pub calendar_write: stagecoach_journal::calendar::Write,
    pub before: Option<stagecoach_types::calendar::Event>,
    pub proposed: Option<stagecoach_types::calendar::Event>,
    pub operation: String,
}
impl CalendarConfirmation {
    fn recipients(&self) -> String {
        let mut attendees: Vec<_> = self
            .before
            .iter()
            .chain(self.proposed.iter())
            .flat_map(|e| e.attendees.iter().map(|a| a.address.clone()))
            .collect();
        attendees.sort();
        attendees.dedup();
        attendees.join(", ")
    }
}
#[derive(Serialize, Deserialize)]
struct SealedAction {
    action: PendingAction,
    token: String,
}

/// The person-facing contents of one stored outbox payload, decoded by the module that wrote
/// it. Labels are display text: a payload that cannot be read yields `None`, and the caller
/// falls back to plain words instead of guessing the JSON shape.
#[expect(
    clippy::large_enum_variant,
    reason = "One decoded receipt is consumed per operation; retain direct payload ownership."
)]
pub(crate) enum Sealed {
    Draft(MailDraft),
    Send(MailDraft),
    Event(CalendarConfirmation),
}
pub(crate) fn sealed_contents(row: &OutboxRecord) -> Option<Sealed> {
    if row.kind == stagecoach_types::OutboxKind::Draft {
        return serde_json::from_str::<MailDraft>(&row.payload)
            .ok()
            .map(Sealed::Draft);
    }
    let sealed: SealedAction = serde_json::from_str(&row.payload).ok()?;
    match (sealed.action, row.kind) {
        (PendingAction::Mail(d), stagecoach_types::OutboxKind::Send) => Some(Sealed::Send(d)),
        (PendingAction::Calendar(c), stagecoach_types::OutboxKind::Event) => Some(Sealed::Event(c)),
        _ => None,
    }
}

/// Uses the Core's store connection. Tokens and payloads never enter public responses.
pub struct MailWorkflow<'a> {
    pub store: &'a dyn Store,
    pub writer: &'a dyn MailBackend,
}
impl MailWorkflow<'_> {
    fn authoritative(&self, mut draft: MailDraft) -> Result<MailDraft, FunctionError> {
        if let (Some(key), Some(folder)) = (&draft.reply_key, &draft.reply_folder) {
            let key = stagecoach_types::MailKey(key.clone());
            let at = db(self.writer.find(folder, &key))?.ok_or(FunctionError::OperationFailed)?;
            let message = db(self.writer.read(&at))?;
            if message.envelope.key != key || message.envelope.at != at {
                return Err(FunctionError::OperationFailed);
            }
            draft.to = message.envelope.from_addr;
            let subject = message.envelope.subject;
            draft.subject = if subject
                .get(..3)
                .is_some_and(|s| s.eq_ignore_ascii_case("re:"))
            {
                subject
            } else {
                format!("Re: {subject}")
            };
        }
        draft.validate()?;
        Ok(draft)
    }
    pub fn draft(
        &self,
        subject: &str,
        set_id: &str,
        draft: MailDraft,
    ) -> Result<PendingOutput, FunctionError> {
        let draft = self.authoritative(draft)?;
        let _lock = db(self.store.lock())?;
        let row = self.row(
            subject,
            set_id,
            stagecoach_types::OutboxKind::Draft,
            OutboxState::Saving,
            serde_json::to_string(&draft).unwrap(),
        );
        db_said(self.store.insert_outbox(&row))?;
        if let Ok(saved) = self.writer.save_draft(&MailComposition::from(&draft)) {
            let backend = db(serde_json::to_string(&saved))?;
            db(self.store.finish_outbox(
                &row.id,
                OutboxState::Saving,
                OutboxState::Saved,
                Some(&backend),
                None,
            ))?;
        }
        self.show(subject, &row.id, chrono::Utc::now().timestamp())
    }
    fn row(
        &self,
        subject: &str,
        set_id: &str,
        kind: stagecoach_types::OutboxKind,
        state: OutboxState,
        payload: String,
    ) -> OutboxRecord {
        OutboxRecord {
            id: new_id(),
            set_id: set_id.into(),
            subject: subject.into(),
            kind,
            state,
            payload,
            backend_id: None,
            token_hash: None,
            expires: 0,
            result: None,
            at: chrono::Utc::now().timestamp(),
        }
    }
    fn get(&self, subject: &str, id: &str) -> Result<OutboxRecord, FunctionError> {
        db(self.store.outbox(id))?
            .filter(|r| r.subject == subject && !subject.is_empty())
            .ok_or(FunctionError::OperationFailed)
    }
    pub(crate) fn undo_draft(
        &self,
        ctx: &crate::core::Ctx,
        id: &str,
    ) -> Result<PendingOutput, FunctionError> {
        let _lock = db(self.store.lock())?;
        let row = self.get(&ctx.subject, id)?;
        if row.kind != stagecoach_types::OutboxKind::Draft {
            return Err(FunctionError::OperationFailed);
        }
        // Already deleted is a no-op undo, not a failure.
        if row.state == OutboxState::Deleted {
            return self.show(&ctx.subject, id, chrono::Utc::now().timestamp());
        }
        if row.state != OutboxState::Saved {
            return Err(FunctionError::OperationFailed);
        }
        let saved: SavedDraft = db(serde_json::from_str(
            row.backend_id
                .as_deref()
                .ok_or(FunctionError::OperationFailed)?,
        ))?;
        db(self
            .store
            .finish_outbox(id, OutboxState::Saved, OutboxState::Deleting, None, None))?;
        ctx.count_outbox_undo();
        db(self.writer.delete_draft(&saved))?;
        db(self
            .store
            .finish_outbox(id, OutboxState::Deleting, OutboxState::Deleted, None, None))?;
        self.show(&ctx.subject, id, chrono::Utc::now().timestamp())
    }
    /// Discard a still-pending row because its set is being undone: what was prepared is
    /// not done, so removing it *is* the reversal. No token is needed (this is the owner's
    /// undo, not a confirmation); a row whose confirmation already left is not pending and
    /// is refused by the compare-and-set.
    pub(crate) fn discard_pending(
        &self,
        ctx: &crate::core::Ctx,
        id: &str,
    ) -> Result<(), FunctionError> {
        let _lock = db(self.store.lock())?;
        let row = self.get(&ctx.subject, id)?;
        if row.state != OutboxState::Pending {
            return Err(FunctionError::OperationFailed);
        }
        db(self
            .store
            .finish_outbox(id, OutboxState::Pending, OutboxState::Discarded, None, None))?;
        ctx.count_outbox_undo();
        Ok(())
    }
    pub fn pending(
        &self,
        subject: &str,
        set_id: &str,
        draft: MailDraft,
        now: i64,
    ) -> Result<PendingOutput, FunctionError> {
        let draft = self.authoritative(draft)?;
        self.pending_action(subject, set_id, PendingAction::Mail(draft), now)
    }
    pub fn pending_calendar(
        &self,
        subject: &str,
        set_id: &str,
        proposal: CalendarConfirmation,
        now: i64,
    ) -> Result<PendingOutput, FunctionError> {
        self.pending_action(subject, set_id, PendingAction::Calendar(proposal), now)
    }
    fn pending_action(
        &self,
        subject: &str,
        set_id: &str,
        action: PendingAction,
        now: i64,
    ) -> Result<PendingOutput, FunctionError> {
        let row = self.pending_row(subject, set_id, action, now)?;
        db_said(self.store.insert_outbox(&row))?;
        self.show(subject, &row.id, now)
    }
    fn pending_row(
        &self,
        subject: &str,
        set_id: &str,
        action: PendingAction,
        now: i64,
    ) -> Result<OutboxRecord, FunctionError> {
        if subject.is_empty() {
            return Err(FunctionError::Unavailable);
        }
        let token = new_id();
        let kind = if matches!(action, PendingAction::Mail(_)) {
            stagecoach_types::OutboxKind::Send
        } else {
            stagecoach_types::OutboxKind::Event
        };
        let mut row = self.row(
            subject,
            set_id,
            kind,
            OutboxState::Pending,
            db(serde_json::to_string(&SealedAction {
                action,
                token: token.clone(),
            }))?,
        );
        row.token_hash = Some(hash(&token));
        row.expires = now + 900;
        row.at = now;
        Ok(row)
    }
    pub fn show(&self, subject: &str, id: &str, now: i64) -> Result<PendingOutput, FunctionError> {
        let row = self.get(subject, id)?;
        Self::show_record(&row, now, db(self.store.set_is_closed(&row.set_id))?)
    }
    pub(crate) fn show_record(
        row: &OutboxRecord,
        now: i64,
        closed: bool,
    ) -> Result<PendingOutput, FunctionError> {
        let stored = row.state;
        let state = match stored {
            OutboxState::Pending if row.expires <= now => ItemState::Expired,
            OutboxState::Pending => ItemState::Pending,
            OutboxState::Sending => ItemState::Sending,
            OutboxState::Confirmed => ItemState::Confirmed,
            OutboxState::Unverified => ItemState::Unverified,
            OutboxState::Discarded => ItemState::Discarded,
            OutboxState::Rejected => ItemState::Rejected,
            OutboxState::Saving => ItemState::Saving,
            OutboxState::Saved => ItemState::Saved,
            OutboxState::Deleting => ItemState::Deleting,
            OutboxState::Deleted => ItemState::Deleted,
        };
        let mut result: Option<Value> = row
            .result
            .as_deref()
            .map(serde_json::from_str::<Value>)
            .transpose()
            .map_err(|_| FunctionError::OperationFailed)?
            .filter(|v| !v.is_null());
        if let Some(map) = result.as_mut().and_then(Value::as_object_mut) {
            map.remove("error");
        }
        let action = if row.kind == stagecoach_types::OutboxKind::Draft {
            PendingAction::Mail(db(serde_json::from_str(&row.payload))?)
        } else {
            db(serde_json::from_str::<SealedAction>(&row.payload))?.action
        };
        let mut output = PendingOutput {
            pending_id: row.id.clone(), set_id: row.set_id.clone(),
            kind: OutboxKind::Draft, state, expires_at: row.expires,
            confirmation_available: state == ItemState::Pending && !closed,
            incomplete: stored.is_uncertain(),
            instructions: "Use changes({set_id}) to review. Confirmations expire in 15 minutes and cannot be replayed.".into(),
            subject: String::new(), to: String::new(), body: String::new(),
            editable: None, operation: None, before: None, proposed: None, result,
        };
        match action {
            PendingAction::Mail(d) => {
                if row.kind != stagecoach_types::OutboxKind::Draft {
                    output.kind = OutboxKind::Mail;
                    output.editable = Some(!closed);
                }
                output.subject = d.subject;
                output.to = d.to;
                output.body = d.body;
            }
            PendingAction::Calendar(c) => {
                let event = c
                    .proposed
                    .as_ref()
                    .or(c.before.as_ref())
                    .expect("calendar preview has an event");
                output.kind = OutboxKind::Event;
                output.subject = event.title.clone();
                output.to = c.recipients();
                output.body = event.description.clone().unwrap_or_default();
                output.editable = Some(false);
                output.operation = Some(c.operation);
                output.before = c.before;
                output.proposed = c.proposed;
            }
        }
        Ok(output)
    }
    pub fn confirmation_preview(
        &self,
        subject: &str,
        id: &str,
        now: i64,
    ) -> Result<(Value, String), FunctionError> {
        let row = self.get(subject, id)?;
        if row.state != OutboxState::Pending || row.expires <= now {
            return Err(FunctionError::OperationFailed);
        }
        let sealed: SealedAction = db(serde_json::from_str(&row.payload))?;
        Ok((
            db(serde_json::to_value(self.show(subject, id, now)?))?,
            sealed.token,
        ))
    }
    pub fn apply(
        &self,
        subject: &str,
        input: ApplyInput,
        clock: impl Fn() -> i64,
        calendar: Option<&crate::calendar::Backend>,
    ) -> Result<PendingOutput, FunctionError> {
        if input.body.as_ref().is_some_and(|b| b.len() > 65536)
            || (!matches!(input.action, ApplyAction::Edit) && input.body.is_some())
        {
            return Err(FunctionError::InvalidArguments);
        }
        let row = self.get(subject, &input.pending_id)?;
        let mut sealed: SealedAction = db(serde_json::from_str(&row.payload))?;
        if matches!(input.action, ApplyAction::Edit) {
            match &mut sealed.action {
                PendingAction::Mail(d) => {
                    d.body = input.body.ok_or(FunctionError::InvalidArguments)?;
                    d.validate()?;
                }
                _ => {
                    return Err(FunctionError::CalendarRefused(
                        "discard and prepare the edited event again".into(),
                    ))
                }
            }
            let now = clock();
            let replacement = self.pending_row(subject, &row.set_id, sealed.action, now)?;
            db_said(self.store.replace_pending_mail(
                &row.id,
                &hash(&input.card_token),
                now,
                &replacement,
            ))?;
            return self.show(subject, &replacement.id, now);
        }
        // Acquire the backend before the operation guard, as for other calendar writes.
        // Keep the guard from the durable claim through the external call and its receipt.
        let confirming = matches!(input.action, ApplyAction::Confirm);
        let backend = if confirming && matches!(sealed.action, PendingAction::Calendar(_)) {
            Some(
                calendar
                    .ok_or(FunctionError::CalendarUnavailable)?
                    .lock()
                    .map_err(|_| FunctionError::CalendarFailed)?,
            )
        } else {
            None
        };
        let guard = confirming
            .then(|| db(stagecoach_types::OpLockGuard::acquire(self.store)))
            .transpose()?;
        let now = clock();
        let claim = if confirming {
            OutboxState::Sending
        } else {
            OutboxState::Discarded
        };
        if !db(self
            .store
            .claim_outbox(&row.id, subject, &hash(&input.card_token), now, claim))?
        {
            return Err(FunctionError::OperationFailed);
        }
        let mut immediate_result = None;
        if let Some(guard) = guard {
            // The committed claim precedes every remote submission. A crash cannot replay it.
            let (state, durable_result) = match sealed.action {
                PendingAction::Mail(d) => (
                    if self.writer.send(&MailComposition::from(&d)).is_ok() {
                        OutboxState::Confirmed
                    } else {
                        OutboxState::Unverified
                    },
                    None,
                ),
                PendingAction::Calendar(c) => match execute_calendar(
                    backend
                        .as_deref()
                        .ok_or(FunctionError::CalendarUnavailable)?
                        .as_ref(),
                    &guard,
                    c.calendar_write,
                    WriteIntent::Confirmed {
                        set_id: &row.set_id,
                    },
                ) {
                    Ok(v) => (
                        if v.incomplete {
                            OutboxState::Unverified
                        } else {
                            OutboxState::Confirmed
                        },
                        Some(db(serde_json::to_value(v))?),
                    ),
                    Err(e) => {
                        immediate_result = Some(json!({"error":e.to_string()}));
                        (
                            if matches!(
                                e,
                                FunctionError::CalendarConflict | FunctionError::CalendarRefused(_)
                            ) {
                                OutboxState::Rejected
                            } else {
                                OutboxState::Unverified
                            },
                            None,
                        )
                    }
                },
            };
            let result = durable_result.map(|v| v.to_string());
            db(self.store.finish_outbox(
                &row.id,
                OutboxState::Sending,
                state,
                None,
                result.as_deref(),
            ))?;
        }
        let mut output = self.show(subject, &row.id, now)?;
        if let Some(result) = immediate_result {
            output.result = Some(result);
        }
        Ok(output)
    }
}
