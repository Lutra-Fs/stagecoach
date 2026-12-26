//! Synchronous capabilities. Every durable handle is explicit and independent of sessions.
use crate::{confirmation::MailWorkflow, registry::*};
use serde::Serialize;
use serde_json::Value;
use stagecoach_journal::Mover;
use stagecoach_types::{self as core, calendar::Component, MailBackend, Store};
use std::sync::Mutex;

pub(crate) mod undo;

#[derive(Clone, Default)]
enum Origin {
    Cli,
    #[default]
    Mcp,
}

#[derive(Clone, Default)]
pub struct Ctx {
    origin: Origin,
    pub subject: String,
    pub set_id: String,
}
impl Ctx {
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            origin: Origin::Mcp,
            subject: subject.into(),
            set_id: crate::confirmation::new_id(),
        }
    }
    pub fn for_cli() -> Self {
        Self {
            origin: Origin::Cli,
            ..Self::new("cli")
        }
    }
    fn via(&self) -> &'static str {
        match self.origin {
            Origin::Cli => "cli",
            Origin::Mcp => "mcp",
        }
    }
}
pub struct Core {
    output_scope: String,
    mail: Mutex<Box<dyn MailBackend + Send>>,
    store: Box<dyn Store + Send + Sync>,
    folders: Vec<String>,
    calendar: Option<crate::calendar::Backend>,
    calendar_timezone: String,
    auto_move: core::AutoMove,
    scorer_enabled: bool,
    lists: crate::calendar::Lists,
    matters: Option<stagecoach_matters::mem::Config>,
    owner_addresses: Vec<String>,
}
fn failed<T, E>(r: Result<T, E>) -> Result<T, FunctionError> {
    r.map_err(|_| FunctionError::OperationFailed)
}
fn value(v: impl Serialize) -> Result<Value, FunctionError> {
    failed(serde_json::to_value(v))
}
fn check_reconciliation(
    result: Result<Vec<stagecoach_journal::MoveOutcome>, stagecoach_journal::MoveError>,
) -> Result<(), FunctionError> {
    let reconciled = failed(result)?;
    if reconciled
        .iter()
        .any(|m| m.state != core::MoveState::Executed && m.state != core::MoveState::Rejected)
    {
        return Err(FunctionError::OperationFailed);
    }
    Ok(())
}
impl Core {
    pub fn new(
        mail: impl MailBackend + Send + 'static,
        store: impl Store + Send + Sync + 'static,
        folders: Vec<String>,
    ) -> Self {
        Self {
            output_scope: crate::confirmation::new_id(),
            mail: Mutex::new(Box::new(mail)),
            store: Box::new(store),
            folders,
            calendar: None,
            calendar_timezone: "UTC".into(),
            auto_move: Default::default(),
            scorer_enabled: false,
            lists: Default::default(),
            matters: None,
            owner_addresses: Vec::new(),
        }
    }
    pub fn output_scope(&self, subject: &str) -> String {
        format!("{}:{}", self.output_scope, subject)
    }
    /// Whether mail can become a to-do here: a calendar backend is configured and
    /// `[calendar] todo_list` names a list. One definition, used by every surface that
    /// shows the action (`status`, `read`).
    pub fn todo_available(&self) -> bool {
        self.calendar.is_some() && self.lists.todo.is_some()
    }
    pub fn with_policy(mut self, policy: core::AutoMove, scorer_enabled: bool) -> Self {
        self.auto_move = policy;
        self.scorer_enabled = scorer_enabled;
        self
    }
    pub fn with_list_groups(mut self, groups: stagecoach_matters::live::ListGroups) -> Self {
        self.lists.groups = groups;
        self
    }

    pub fn with_matters(
        mut self,
        mem: stagecoach_matters::mem::Config,
        owner_addresses: Vec<String>,
    ) -> Self {
        self.owner_addresses = owner_addresses;
        self.matters = Some(mem);
        self
    }
    pub fn with_calendar(
        mut self,
        backend: Box<dyn core::calendar::CalendarBackend + Send>,
        zone: String,
    ) -> Self {
        self.calendar = Some(Mutex::new(backend));
        self.calendar_timezone = zone;
        self
    }
    pub fn with_event_calendar(mut self, name: Option<String>) -> Self {
        self.lists.event_calendar = name.filter(|n| !n.trim().is_empty());
        self
    }
    /// Configure where mail becomes a to-do and how the message is linked. Both lists are
    /// calendar *names* resolved against `calendar.calendars` at write time, so a renamed
    /// calendar fails loudly instead of writing into an id guessed at startup.
    pub fn with_todo_lists(
        mut self,
        todo_list: Option<String>,
        waiting_list: Option<String>,
        mail_link: Option<String>,
    ) -> Self {
        self.lists.todo = todo_list.filter(|n| !n.trim().is_empty());
        self.lists.waiting = waiting_list.filter(|n| !n.trim().is_empty());
        self.lists.mail_link = mail_link.filter(|t| !t.trim().is_empty());
        self
    }
    /// Reconcile open mail move intents only when SQLite actually holds any,
    /// releasing `Core::mail` immediately afterwards.
    fn reconcile_open_intents(&self) -> Result<(), FunctionError> {
        if failed(self.store.open_intents())?.is_empty() {
            return Ok(());
        }
        let mail = failed(self.mail.lock())?;
        check_reconciliation(
            Mover::new(&**mail, &*self.store, self.folders.iter().cloned()).reconcile(),
        )
    }
    /// One call answers "what needs my decision?": `needs_you` and `decisions` count it, the
    /// groups list it newest first. `group` and `limit` narrow what is listed, never the counts.
    pub fn status(&self, input: StatusInput, ctx: &Ctx) -> Result<StatusOutput, FunctionError> {
        if input
            .group
            .as_deref()
            .is_some_and(|group| !GROUPS.contains(&group))
        {
            return Err(FunctionError::InvalidArguments);
        }
        let inbox = {
            let mail = failed(self.mail.lock())?;
            failed(mail.list(core::INBOX, usize::MAX))?
        };
        status(
            inbox,
            &*self.store,
            &StatusScope {
                auto_move: &self.auto_move,
                scorer_enabled: self.scorer_enabled,
                folders: &self.folders,
                todo_available: self.todo_available(),
                subject: &ctx.subject,
            },
            &input,
        )
    }
    pub fn search(&self, input: SearchInput) -> Result<SearchOutput, FunctionError> {
        if !(1..=100).contains(&input.limit) || input.folder.trim().is_empty() {
            return Err(FunctionError::InvalidArguments);
        }
        let offset = offset(input.cursor.as_deref())?;
        let count = offset
            .checked_add(input.limit + 1)
            .filter(|n| *n <= 10000)
            .ok_or(FunctionError::InvalidArguments)?;
        let rows = {
            let mail = failed(self.mail.lock())?;
            failed(mail.search(&input.folder, &input.query, count))?
        };
        let more = rows.len() > offset + input.limit;
        let output = SearchOutput {
            envelopes: rows.into_iter().skip(offset).take(input.limit).collect(),
            cursor: more.then(|| (offset + input.limit).to_string()),
            folders: self.folders.clone(),
        };
        Ok(output)
    }
    pub fn read(&self, input: ReadInput) -> Result<MailOutput, FunctionError> {
        let part = offset(input.part.as_deref())?;
        let key = core::MailKey(input.key);
        let (at, message) = {
            let mail = failed(self.mail.lock())?;
            let at =
                failed(mail.find(&input.folder, &key))?.ok_or(FunctionError::OperationFailed)?;
            let message = failed(mail.read(&at))?;
            (at, message)
        };
        if message.envelope.key != key || message.envelope.at != at {
            return Err(FunctionError::OperationFailed);
        }
        if part > message.body_text.len() || !message.body_text.is_char_boundary(part) {
            return Err(FunctionError::InvalidArguments);
        }
        let end = message.body_text.len();
        Ok(MailOutput {
            untrusted_mail: MailContent {
                headers: message.envelope,
                body_text: message.body_text[part..end].into(),
                attachment_names: message
                    .attachments
                    .into_iter()
                    .map(|a| a.filename)
                    .collect(),
            },
            // Core returns all remaining bytes; only the tool edge produces clipped parts.
            part: None,
            folders: self.folders.clone(),
            todo_available: self.todo_available(),
        })
    }
    pub fn folders(&self) -> Result<FoldersOutput, FunctionError> {
        let mail = failed(self.mail.lock())?;
        Ok(FoldersOutput {
            folders: failed(mail.folders())?,
        })
    }
    pub fn calendar_read(
        &self,
        request: crate::calendar::ReadRequest,
    ) -> Result<crate::registry::CallResult, FunctionError> {
        crate::calendar::read(
            self.calendar.as_ref(),
            &self.calendar_timezone,
            &*self.store,
            request,
            self.matters.is_some(),
            &self.lists,
        )
    }
    pub fn calendar_write(
        &self,
        request: stagecoach_journal::calendar::Write,
        ctx: &Ctx,
    ) -> Result<crate::calendar::CalendarWriteOutput, FunctionError> {
        crate::calendar::mutate(self.calendar.as_ref(), request, &*self.store, ctx)
    }
    pub fn draft(&self, args: Value, ctx: &Ctx) -> Result<Value, FunctionError> {
        self.draft_receipt(args, ctx).and_then(value)
    }
    pub(crate) fn draft_receipt(
        &self,
        args: Value,
        ctx: &Ctx,
    ) -> Result<PendingOutput, FunctionError> {
        if ctx.subject.is_empty() {
            return Err(FunctionError::Unavailable);
        }
        let draft = parse(args)?;
        let mail = failed(self.mail.lock())?;
        MailWorkflow {
            store: &*self.store,
            writer: &**mail,
        }
        .draft(&ctx.subject, &ctx.set_id, draft)
    }
    pub fn send(&self, args: Value, ctx: &Ctx) -> Result<Value, FunctionError> {
        self.send_receipt(args, ctx).and_then(value)
    }
    pub(crate) fn send_receipt(
        &self,
        args: Value,
        ctx: &Ctx,
    ) -> Result<PendingOutput, FunctionError> {
        let draft: crate::confirmation::MailDraft = parse(args)?;
        let draft = if draft.reply_key.is_some() && draft.reply_folder.is_some() {
            let mail = failed(self.mail.lock())?;
            crate::confirmation::authoritative_draft(&**mail, draft)?
        } else {
            draft.validate()?;
            draft
        };
        crate::confirmation::pending_action(
            &*self.store,
            &ctx.subject,
            &ctx.set_id,
            crate::confirmation::PendingAction::Mail(draft),
            chrono::Utc::now().timestamp(),
        )
    }
    pub fn confirmation_preview(
        &self,
        subject: &str,
        id: &str,
    ) -> Result<(Value, String), FunctionError> {
        crate::confirmation::confirmation_preview(
            &*self.store,
            subject,
            id,
            chrono::Utc::now().timestamp(),
        )
    }
    pub fn apply(&self, args: Value, ctx: &Ctx) -> Result<Value, FunctionError> {
        self.apply_receipt(args, ctx).and_then(value)
    }
    pub(crate) fn apply_receipt(
        &self,
        args: Value,
        ctx: &Ctx,
    ) -> Result<PendingOutput, FunctionError> {
        crate::confirmation::apply_with(
            &*self.store,
            &ctx.subject,
            parse(args)?,
            || chrono::Utc::now().timestamp(),
            self.calendar.as_ref(),
            crate::confirmation::MailAccess::Lazy(&self.mail),
        )
    }
    pub fn changes(&self, input: ChangesInput, ctx: &Ctx) -> Result<Value, FunctionError> {
        self.changes_receipt(input, ctx).and_then(value)
    }
    pub(crate) fn changes_receipt(
        &self,
        input: ChangesInput,
        ctx: &Ctx,
    ) -> Result<ChangesOutput, FunctionError> {
        if let Some(id) = input.pending_id {
            let row = failed(self.store.outbox(&id))?
                .filter(|r| {
                    r.subject == ctx.subject && Some(r.set_id.as_str()) == input.set_id.as_deref()
                })
                .ok_or(FunctionError::InvalidArguments)?;
            let closed = failed(self.store.set_is_closed(&row.set_id))?;
            let item = MailWorkflow::show_record(&row, chrono::Utc::now().timestamp(), closed)?;
            return Ok(ChangesOutput::Set(ChangeSet {
                set_id: row.set_id,
                incomplete: item.incomplete,
                items: vec![item],
                changes: vec![],
                calendar: vec![],
                undo_note: None,
                undo_stop: None,
                memory_pending: None,
                undo_instructions: "Use act with this set_id for reversible changes.".into(),
            }));
        }
        match input.set_id {
            Some(id) => {
                change_set(&self.mail, &*self.store, &id, &ctx.subject).map(ChangesOutput::Set)
            }
            None => recent_sets(&*self.store, &ctx.subject).map(ChangesOutput::Recent),
        }
    }
    /// Prepared items of one set that still wait for this subject's confirmation.
    pub(crate) fn pending_in_set(
        &self,
        set_id: &str,
        subject: &str,
    ) -> Result<Vec<PendingRef>, FunctionError> {
        Ok(failed(self.store.pending_outbox(
            Some(set_id),
            subject,
            chrono::Utc::now().timestamp(),
        ))?
        .into_iter()
        .map(|row| PendingRef {
            pending_id: row.id,
            set_id: row.set_id,
            expires_at: row.expires,
        })
        .collect())
    }
    pub(crate) fn ensure_run_settled(&self, ctx: &Ctx) -> Result<(), FunctionError> {
        let mut status = failed(self.store.set_move_status(&ctx.set_id))?;
        // A lost move reply may already have changed the mailbox. Resolve the intent
        // before the next write proceeds.
        if status.has_intent_move {
            let mail = failed(self.mail.lock())?;
            check_reconciliation(
                Mover::new(&**mail, &*self.store, self.folders.iter().cloned()).reconcile(),
            )?;
            drop(mail);
            status = failed(self.store.set_move_status(&ctx.set_id))?;
        }
        // An ambiguous move in this run's set halts the run, also after a caught error.
        if status.has_unverified_move {
            return Err(FunctionError::OperationFailed);
        }
        Ok(())
    }
    pub fn act(&self, input: ActInput, ctx: &Ctx) -> Result<Value, FunctionError> {
        self.act_receipt(input, ctx).and_then(ChangeSet::into_value)
    }
    /// Complete the unique open copy of a matter and retain its operation lock through the receipt.
    pub fn complete_matter_uid(&self, uid: &str, ctx: &Ctx) -> Result<ChangeSet, String> {
        let backend = self
            .calendar
            .as_ref()
            .ok_or(FunctionError::CalendarUnavailable.to_string())?;
        // Follow the global lock order: Core::mail -> Core::calendar -> OpLockGuard -> SqliteStore::db.
        let mail = failed(self.mail.lock()).map_err(|e| e.to_string())?;
        let store = &*self.store;
        let backend = backend
            .lock()
            .map_err(|_| FunctionError::CalendarFailed.to_string())?;
        let guard = core::OpLockGuard::acquire(store).map_err(|e| e.to_string())?;
        let target = stagecoach_matters::live::completion_target(
            uid,
            &**backend,
            &guard,
            &self.lists.groups,
            self.lists.todo.as_deref(),
            self.lists.waiting.as_deref(),
        )?;
        let input = crate::calendar::TodoRevision {
            calendar: target.calendar,
            id: target.id,
            expected_revision: target
                .revision
                .ok_or("missing revision; refresh the to-do")?,
        };
        check_reconciliation(Mover::reconcile_locked(&**mail, &guard))
            .map_err(|e| e.to_string())?;
        drop(mail);
        let output = crate::calendar::complete_locked(&**backend, &guard, input, ctx)
            .map_err(|e| e.to_string())?;
        drop(guard);
        drop(backend);
        let mut receipt =
            change_set(&self.mail, store, &ctx.set_id, &ctx.subject).map_err(|e| e.to_string())?;
        receipt.incomplete |= output.incomplete();
        Ok(receipt)
    }
    pub fn act_receipt(&self, input: ActInput, ctx: &Ctx) -> Result<ChangeSet, FunctionError> {
        let store = &*self.store;
        let mut incomplete = false;
        let mut memory_pending = false;
        let mut reasons = std::collections::BTreeMap::new();
        // An undo walk's own words: where it stopped (naming the set that holds the
        // blocking item) and what could not be taken back. This call only; never stored.
        let mut stops: Vec<(String, String)> = Vec::new();
        let mut irreversible: Vec<String> = Vec::new();
        let mut undo_note = String::new();
        let mut undo_stop: Option<String> = None;
        // A pending event review is resolved by this call: its event exists, or its mail was filed.
        let mut event_created: Option<core::MailKey> = None;
        match input {
            ActInput::Archive { keys, folder }
            | ActInput::Trash { keys, folder }
            | ActInput::Move {
                keys,
                folder,
                to: _,
            } if keys.is_empty() || folder.trim().is_empty() => {
                self.reconcile_open_intents()?;
                return Err(FunctionError::InvalidArguments);
            }
            ActInput::Todo { key, folder, .. }
                if key.trim().is_empty() || folder.trim().is_empty() =>
            {
                self.reconcile_open_intents()?;
                return Err(FunctionError::InvalidArguments);
            }
            ActInput::CompleteTodo {
                calendar,
                id,
                expected_revision,
                ..
            } if calendar.trim().is_empty()
                || id.trim().is_empty()
                || expected_revision.trim().is_empty() =>
            {
                self.reconcile_open_intents()?;
                return Err(FunctionError::InvalidArguments);
            }
            ActInput::Archive { keys, folder } => {
                let mail = failed(self.mail.lock())?;
                check_reconciliation(
                    Mover::new(&**mail, store, self.folders.iter().cloned())
                        .with_set(Some(&ctx.set_id), None)
                        .reconcile(),
                )?;
                incomplete = move_batch(
                    MoveBatch {
                        mail: &**mail,
                        store,
                        folders: &self.folders,
                        ctx,
                    },
                    keys,
                    &folder,
                    core::ARCHIVE,
                    &mut reasons,
                )?;
            }
            // Trash is a move like any other: flagged mail and mail that is not where the
            // caller said are refused, and the move is undoable while the mailbox keeps it.
            ActInput::Trash { keys, folder } => {
                let mail = failed(self.mail.lock())?;
                check_reconciliation(
                    Mover::new(&**mail, store, self.folders.iter().cloned())
                        .with_set(Some(&ctx.set_id), None)
                        .reconcile(),
                )?;
                incomplete = move_batch(
                    MoveBatch {
                        mail: &**mail,
                        store,
                        folders: &self.folders,
                        ctx,
                    },
                    keys,
                    &folder,
                    core::TRASH,
                    &mut reasons,
                )?;
            }
            ActInput::Move { keys, folder, to } => {
                let mail = failed(self.mail.lock())?;
                check_reconciliation(
                    Mover::new(&**mail, store, self.folders.iter().cloned())
                        .with_set(Some(&ctx.set_id), None)
                        .reconcile(),
                )?;
                incomplete = move_batch(
                    MoveBatch {
                        mail: &**mail,
                        store,
                        folders: &self.folders,
                        ctx,
                    },
                    keys,
                    &folder,
                    &to,
                    &mut reasons,
                )?;
            }
            ActInput::AnswerMatter {
                uid,
                question_id,
                answer,
            } => {
                self.reconcile_open_intents()?;
                let mem = self
                    .matters
                    .as_ref()
                    .ok_or(FunctionError::CalendarUnavailable)?;
                let backend = self
                    .calendar
                    .as_ref()
                    .ok_or(FunctionError::CalendarUnavailable)?
                    .lock()
                    .map_err(|_| FunctionError::CalendarFailed)?;
                let mut session = stagecoach_matters::live::Session::open(
                    &**backend,
                    store,
                    stagecoach_matters::live::ListScope {
                        action: self.lists.todo.as_deref().unwrap_or_default(),
                        waiting: self.lists.waiting.as_deref().unwrap_or_default(),
                        groups: &self.lists.groups,
                    },
                    &ctx.set_id,
                    false,
                )
                .map_err(FunctionError::CalendarRefused)?;
                session
                    .answer(&uid, &question_id, answer)
                    .map_err(FunctionError::CalendarRefused)?;
                drop(session);
                drop(backend);
                memory_pending = mem.nmem.is_some();
            }
            ActInput::Event(input) => {
                self.reconcile_open_intents()?;
                if input.key.trim().is_empty() || input.folder.trim().is_empty() {
                    return Err(FunctionError::InvalidArguments);
                }
                // The event exists (written now, or already there): the review is answered.
                event_created = Some(core::MailKey(input.key.clone()));
                incomplete = crate::calendar::mail_event(
                    crate::calendar::MailServices {
                        calendar: self.calendar.as_ref(),
                        mail: &self.mail,
                        store,
                    },
                    input,
                    &self.lists,
                    &self.calendar_timezone,
                    ctx,
                )?;
            }
            ActInput::Todo { key, folder, due } => {
                self.reconcile_open_intents()?;
                let created = crate::calendar::mail_todo(
                    crate::calendar::MailServices {
                        calendar: self.calendar.as_ref(),
                        mail: &self.mail,
                        store,
                    },
                    crate::calendar::MailTodo { key, folder, due },
                    &self.lists,
                    self.matters
                        .as_ref()
                        .map(|_| self.owner_addresses.as_slice()),
                    &self.calendar_timezone,
                    ctx,
                )?;
                // A refused or unconfirmed create is an incomplete batch, exactly as a
                // refused move is: the result's calendar rows carry the reason.
                incomplete |= created;
                if created {
                    event_created = None;
                }
            }
            ActInput::CompleteTodo {
                calendar,
                id,
                expected_revision,
            } => {
                self.reconcile_open_intents()?;
                let backend = self
                    .calendar
                    .as_ref()
                    .ok_or(FunctionError::CalendarUnavailable)?
                    .lock()
                    .map_err(|_| FunctionError::CalendarFailed)?;
                let guard = failed(core::OpLockGuard::acquire(store))?;
                let result = crate::calendar::complete_locked(
                    &**backend,
                    &guard,
                    crate::calendar::TodoRevision {
                        calendar,
                        id,
                        expected_revision,
                    },
                    ctx,
                )?;
                incomplete |= result.incomplete();
            }
            ActInput::Undo { set_id } => {
                self.reconcile_open_intents()?;
                let walked = undo::walk(
                    self.calendar.as_ref(),
                    &self.lists,
                    &self.mail,
                    store,
                    &self.folders,
                    &set_id,
                    ctx,
                )?;
                // An irreversible item does not stop the walk, but the call is still
                // incomplete: something in this set could not be taken back.
                incomplete |= walked.stop.is_some() || !walked.irreversible.is_empty();
                if let Some(stop) = walked.stop {
                    stops.push((stop, set_id));
                }
                irreversible.extend(walked.irreversible);
            }
            ActInput::UndoItem {
                move_id,
                change_id,
                pending_id,
            } => {
                self.reconcile_open_intents()?;
                let target = match (move_id, change_id, pending_id) {
                    (Some(id), None, None) => undo::SingleTarget::Move(id),
                    (None, Some(id), None) => undo::SingleTarget::Change(id),
                    (None, None, Some(id)) => undo::SingleTarget::Pending(id),
                    _ => return Err(FunctionError::InvalidArguments),
                };
                let outcome = undo::single(
                    self.calendar.as_ref(),
                    &self.lists,
                    &self.mail,
                    store,
                    &self.folders,
                    target,
                    ctx,
                )?;
                incomplete |= outcome.walk.stop.is_some() || !outcome.walk.irreversible.is_empty();
                if let Some(stop) = outcome.walk.stop {
                    stops.push((stop, outcome.set_id.unwrap_or_else(|| ctx.set_id.clone())));
                }
                irreversible.extend(outcome.walk.irreversible);
            }
        }
        // The walk's stop names the set that holds the blocking item, because this call's
        // own set may hold no rows at all: an unverified item stops the walk before any
        // reversal is written. The set id is also carried as an identity (`undo_stop`), so
        // it survives even when the prose around it is clipped.
        if !stops.is_empty() || !irreversible.is_empty() {
            let mut parts = irreversible;
            parts.extend(stops.iter().map(|(stop, set)| {
                format!("{stop} in change set {set}; inspect changes({{set_id:{set:?}}})")
            }));
            undo_note = parts.join("; ");
            undo_stop = stops.first().map(|(_, set)| set.clone());
        }
        let mut result = change_set(&self.mail, store, &ctx.set_id, &ctx.subject)?;
        result.memory_pending = memory_pending.then_some(true);
        result.incomplete |= incomplete;
        for item in &mut result.changes {
            item.reason = reasons.remove(&item.record.id);
        }
        if !undo_note.is_empty() {
            result.undo_note = Some(undo_note);
            result.undo_stop = undo_stop;
        }
        // Filing a mail answers the event review it carried: the person has dealt with it.
        // A reversal brings mail back to Inbox and resolves nothing.
        let filed: Vec<core::MailKey> = result
            .changes
            .iter()
            .filter(|m| {
                m.record.state == core::MoveState::Executed
                    && m.record.reverses.is_none()
                    && m.record.undone_by.is_none()
                    && !m.record.to.eq_ignore_ascii_case(core::INBOX)
            })
            .map(|m| m.record.key.clone())
            .chain(event_created)
            .collect();
        if !filed.is_empty() {
            let _lock = failed(store.lock())?;
            failed(stagecoach_sync::reviews::forget_absent(store, |key| {
                !filed.contains(key)
            }))?;
        }
        Ok(result)
    }
}
fn offset(cursor: Option<&str>) -> Result<usize, FunctionError> {
    cursor
        .map(str::parse)
        .transpose()
        .map(|v| v.unwrap_or(0))
        .map_err(|_| FunctionError::InvalidArguments)
}
enum Authorization {
    Refused(stagecoach_journal::MoveOutcome),
    Failed,
}
impl From<stagecoach_journal::MoveError> for Authorization {
    fn from(_: stagecoach_journal::MoveError) -> Self {
        Self::Failed
    }
}
/// Services already borrowed under Core's operation locks.
struct MoveBatch<'a> {
    mail: &'a dyn MailBackend,
    store: &'a dyn Store,
    folders: &'a [String],
    ctx: &'a Ctx,
}
fn move_batch(
    batch: MoveBatch<'_>,
    keys: Vec<String>,
    from: &str,
    to: &str,
    reasons: &mut std::collections::BTreeMap<i64, String>,
) -> Result<bool, FunctionError> {
    let MoveBatch {
        mail,
        store,
        folders,
        ctx,
    } = batch;
    if keys.is_empty()
        || keys.iter().any(|k| k.trim().is_empty())
        || keys.iter().collect::<std::collections::HashSet<_>>().len() != keys.len()
    {
        return Err(FunctionError::InvalidArguments);
    }
    let envelopes = failed(mail.list(from, usize::MAX))?;
    let mut refused = false;
    for key in keys {
        let label = envelopes
            .iter()
            .find(|e| e.key.0 == key)
            .map(|e| format!("{} — {} <{}>", e.subject, e.from_name, e.from_addr));
        let key = core::MailKey(key);
        let mover = Mover::new(mail, store, folders.iter().cloned())
            .with_set(Some(&ctx.set_id), label.as_deref());
        let mut authorize = || {
            let at = mail
                .find(from, &key)
                .map_err(stagecoach_journal::MoveError::from)?;
            let reason = if let Some(at) = &at {
                let message = mail.read(at).map_err(stagecoach_journal::MoveError::from)?;
                if message.envelope.key != key || message.envelope.at != *at {
                    Some("Mail identity changed; refresh the plan.")
                } else if from.eq_ignore_ascii_case(core::INBOX) && message.envelope.flagged {
                    Some("flagged mail must stay in Inbox")
                } else {
                    None
                }
            } else {
                Some("mail is absent from the planned source; refresh the plan")
            };
            if let Some(reason) = reason {
                let id = store
                    .record_rejected(stagecoach_types::MoveIntent {
                        key: &key,
                        from,
                        to,
                        via: "mcp",
                        at: chrono::Utc::now().timestamp(),
                        set_id: Some(&ctx.set_id),
                        label: label.as_deref(),
                    })
                    .map_err(stagecoach_journal::MoveError::from)?;
                return Err(Authorization::Refused(stagecoach_journal::MoveOutcome {
                    move_id: Some(id),
                    state: core::MoveState::Rejected,
                    reason: Some(reason.into()),
                }));
            }
            Ok(at.expect("authorized location"))
        };
        let result = match mover.move_authorized(&key, from, to, "mcp", &mut authorize) {
            Ok(outcome) | Err(Authorization::Refused(outcome)) => Ok(outcome),
            Err(Authorization::Failed) => Err(()),
        };
        match result {
            Ok(o) if o.state == core::MoveState::Executed => (),
            Ok(o) => {
                if let (Some(id), Some(reason)) = (o.move_id, o.reason) {
                    reasons.insert(id, reason);
                }
                if matches!(
                    o.state,
                    core::MoveState::Intent | core::MoveState::Unverified
                ) {
                    return Ok(true);
                }
                let record = failed(store.changes(Some(&ctx.set_id), &ctx.subject))?
                    .into_iter()
                    .find_map(|r| match r {
                        core::ChangeRecord::Move(m) if Some(m.id) == o.move_id => Some(m),
                        _ => None,
                    })
                    .ok_or(FunctionError::OperationFailed)?;
                refused |= matches!(move_item(mail, record)?.outcome, ItemState::Refused);
            }
            Err(_) => return Ok(true),
        }
    }
    Ok(refused)
}
fn move_item(mail: &dyn MailBackend, record: MoveRecord) -> Result<MoveItem, FunctionError> {
    let outcome = match record.state {
        MoveState::Executed => ItemState::Done,
        MoveState::Intent | MoveState::Unverified => ItemState::Uncertain,
        MoveState::Rejected => {
            let source = failed(mail.find(&record.from, &record.key))?;
            if record.from == record.to
                || (source.is_none() && failed(mail.find(&record.to, &record.key))?.is_some())
            {
                ItemState::Done
            } else if source.is_none() {
                ItemState::Skipped
            } else {
                ItemState::Refused
            }
        }
    };
    Ok(MoveItem {
        record,
        outcome,
        reason: None,
    })
}

/// Working row for the recent-set list: the records kept while the label is composed.
struct RecentSet {
    set_id: String,
    label: Option<String>,
    at: Option<i64>,
    records: Vec<core::ChangeRecord>,
}
/// What one change set is, said with the typed contents of its records. One function, one place:
/// every view that names a set reads this label. Never the set id; identities stay whole.
fn set_label(records: &[core::ChangeRecord], closed: bool) -> Option<String> {
    let moves = records.iter().filter_map(|r| match r {
        core::ChangeRecord::Move(m) => Some(m),
        _ => None,
    });
    let outbox = records.iter().filter_map(|r| match r {
        core::ChangeRecord::Outbox(r) => Some(r),
        _ => None,
    });
    // One mail is named by the oldest label its records kept.
    fn subject_of(records: &[&core::MoveRecord]) -> Option<String> {
        let mut by_id = records.to_vec();
        by_id.sort_by_key(|m| m.id);
        by_id.iter().find_map(|m| m.label.as_deref()).map(|l| {
            l.split_once(" — ")
                .map(|(subject, _)| subject)
                .unwrap_or(l)
                .to_owned()
        })
    }
    // Moves are summarized per mail, not per record: a mail archived and then moved on is one
    // mail that ended up somewhere, and a reversal brings it back. The store returns rows
    // newest-first, so each mail's history is re-ordered by record id and the last record
    // that changed anything wins; a rejected record changed nothing and is skipped, and a
    // record that never finished (intent or unverified) leaves the mail's place unknown —
    // said, never hidden.
    enum MailOutcome<'a> {
        To(&'a str),
        Back,
        Uncertain,
        /// Every attempt was refused: the mail stayed where it was.
        NotMoved,
    }
    let mut per_mail: std::collections::BTreeMap<&str, Vec<&core::MoveRecord>> = Default::default();
    for m in moves.clone() {
        per_mail.entry(m.key.0.as_str()).or_default().push(m);
    }
    fn outcome_of<'a>(records: &[&'a core::MoveRecord]) -> Option<MailOutcome<'a>> {
        let mut history: Vec<_> = records
            .iter()
            .filter(|m| m.state != core::MoveState::Rejected)
            .copied()
            .collect();
        history.sort_by_key(|m| m.id);
        if history.is_empty() && !records.is_empty() {
            return Some(MailOutcome::NotMoved);
        }
        history.last().map(|m| match m.state {
            core::MoveState::Executed if m.reverses.is_some() => MailOutcome::Back,
            core::MoveState::Executed => MailOutcome::To(&m.to),
            _ => MailOutcome::Uncertain,
        })
    }
    let outcomes: Vec<_> = per_mail
        .values()
        .filter_map(|history| outcome_of(history).map(|outcome| (subject_of(history), outcome)))
        .collect();
    if !outcomes.is_empty() {
        if outcomes.len() == 1 {
            let (subject, outcome) = &outcomes[0];
            let name = subject.as_deref();
            return Some(match outcome {
                MailOutcome::Back => name
                    .map(|s| format!("{s} moved back"))
                    .unwrap_or_else(|| "1 mail moved back".into()),
                MailOutcome::To(t) if *t == core::ARCHIVE => name
                    .map(|s| format!("{s} archived"))
                    .unwrap_or_else(|| "1 mail archived".into()),
                MailOutcome::To(t) => name
                    .map(|s| format!("{s} moved to {t}"))
                    .unwrap_or_else(|| format!("1 mail moved to {t}")),
                MailOutcome::Uncertain => name
                    .map(|s| format!("{s} moved, outcome unverified"))
                    .unwrap_or_else(|| "1 mail moved, outcome unverified".into()),
                MailOutcome::NotMoved => name
                    .map(|s| format!("{s} not moved"))
                    .unwrap_or_else(|| "1 mail not moved".into()),
            });
        }
        let n = outcomes.len();
        let (mut archived, mut back, mut unverified, mut refused) = (0, 0, 0, 0);
        let mut folders: std::collections::BTreeMap<&str, usize> = Default::default();
        for (_, outcome) in &outcomes {
            match outcome {
                MailOutcome::Back => back += 1,
                MailOutcome::Uncertain => unverified += 1,
                MailOutcome::NotMoved => refused += 1,
                MailOutcome::To(t) if *t == core::ARCHIVE => archived += 1,
                MailOutcome::To(t) => *folders.entry(t).or_default() += 1,
            }
        }
        if folders.is_empty() && unverified == 0 && back == 0 && refused == 0 {
            return Some(format!("{n} mails archived"));
        }
        if folders.len() == 1 && archived == 0 && back == 0 && unverified == 0 && refused == 0 {
            return Some(format!(
                "{n} mails moved to {}",
                folders.keys().next().unwrap()
            ));
        }
        if archived == 0 && folders.is_empty() && unverified == 0 && refused == 0 {
            return Some(format!("{n} mails moved back"));
        }
        if archived == 0 && folders.is_empty() && back == 0 && refused == 0 {
            return Some(format!("{n} mails moved, outcome unverified"));
        }
        let mut parts = Vec::new();
        if archived > 0 {
            parts.push(format!("{archived} archived"));
        }
        for (folder, count) in &folders {
            parts.push(format!("{count} to {folder}"));
        }
        if back > 0 {
            parts.push(format!("{back} moved back"));
        }
        if unverified > 0 {
            parts.push(format!("{unverified} outcome unverified"));
        }
        if refused == n {
            return Some(format!("{n} mails not moved"));
        }
        if refused > 0 {
            parts.push(format!("{refused} not moved"));
        }
        return Some(format!("{n} mails moved: {}", parts.join(", ")));
    }
    let claimed = claimed_matter_steps(records);
    let visible_calendar: Vec<_> = records
        .iter()
        .filter_map(|r| match r {
            core::ChangeRecord::Calendar(c)
                if !(c.matter_edit && claimed.contains(&c.id) && is_applied_calendar(c)) =>
            {
                Some(c)
            }
            _ => None,
        })
        .collect();
    if visible_calendar.len() > 1 {
        let n = visible_calendar.len();
        let all_todos = visible_calendar.iter().all(|c| {
            c.operation == "matter"
                || c.proposed
                    .as_ref()
                    .or(c.before.as_ref())
                    .is_some_and(|s| s.event.component == Component::Todo)
        });
        let noun = if all_todos {
            "to-do changes"
        } else {
            "calendar changes"
        };
        return Some(format!("{n} {noun}"));
    }
    if let Some(c) = visible_calendar.first().copied() {
        let title = || {
            c.proposed
                .as_ref()
                .or(c.before.as_ref())
                .map(|s| s.event.title.clone())
                .or_else(|| match &c.mutation {
                    Some(core::calendar::CalendarMutation::Applied { event: Some(e), .. }) => {
                        Some(e.title.clone())
                    }
                    _ => None,
                })
                .unwrap_or_default()
        };
        let is_todo = c
            .proposed
            .as_ref()
            .or(c.before.as_ref())
            .is_some_and(|s| s.event.component == Component::Todo);
        // The label states the actual outcome, not the intention: an interrupted intent
        // (`mutation` still unset) never reads as done, and a refused write says so.
        let what = match c.operation.as_str() {
            "create" if is_todo => format!("{} added to to-dos", title()),
            "create" => format!("{} added", title()),
            "complete" => format!("{} completed", title()),
            "rsvp" => format!("{} answered", title()),
            "delete" => format!("{} deleted", title()),
            "restore_delete" => format!("{} restored", title()),
            "restore_update" => format!("{} restored", title()),
            "undo_create" => format!("{} undone", title()),
            _ => format!("{} changed", title()),
        };
        if c.rejected {
            return Some(format!("{} refused", title()));
        }
        if !matches!(
            c.mutation,
            Some(stagecoach_types::calendar::CalendarMutation::Applied { .. })
        ) {
            return Some(format!("{what}, outcome unverified"));
        }
        return Some(what);
    }
    if let Some(r) = outbox.clone().next() {
        // The typed payload is decoded by the module that wrote it, and the label follows
        // the row's outcome; unreadable payloads fall back to plain words, never an id.
        let contents = crate::confirmation::sealed_contents(r);
        let now = chrono::Utc::now().timestamp();
        let lapsed = r.state == core::OutboxState::Pending && r.expires <= now;
        let words = |subject: Option<&str>, verb: &str| {
            subject
                .filter(|s| !s.is_empty())
                .map(|s| format!("Reply “{s}” {verb}"))
                .unwrap_or_else(|| format!("Reply {verb}"))
        };
        let event_words = |title: Option<&str>, verb: &str| {
            title
                .filter(|t| !t.is_empty())
                .map(|t| format!("{t} {verb}"))
                .unwrap_or_else(|| format!("Event {verb}"))
        };
        let title = |p: &crate::confirmation::CalendarConfirmation| {
            p.proposed
                .as_ref()
                .or(p.before.as_ref())
                .map(|e| e.title.clone())
                .unwrap_or_default()
        };
        match r.kind {
            // A draft saved for the person: named by its own subject.
            stagecoach_types::OutboxKind::Draft => {
                let subject = match &contents {
                    Some(crate::confirmation::Sealed::Draft(d)) => Some(d.subject.clone()),
                    _ => None,
                };
                // An in-progress state (save or delete committed, backend answer never came)
                // never claims the draft exists — or is gone.
                return Some(match r.state {
                    core::OutboxState::Saved => words(subject.as_deref(), "saved"),
                    core::OutboxState::Deleted => words(subject.as_deref(), "deleted"),
                    core::OutboxState::Deleting => words(subject.as_deref(), "being deleted"),
                    core::OutboxState::Saving => words(subject.as_deref(), "being saved"),
                    _ => words(subject.as_deref(), "saved, outcome unverified"),
                });
            }
            stagecoach_types::OutboxKind::Send => {
                let subject = match &contents {
                    Some(crate::confirmation::Sealed::Send(d)) => Some(d.subject.clone()),
                    _ => None,
                };
                let said = match r.state {
                    core::OutboxState::Confirmed => words(subject.as_deref(), "sent"),
                    core::OutboxState::Unverified => {
                        words(subject.as_deref(), "sent, outcome unverified")
                    }
                    core::OutboxState::Discarded => words(subject.as_deref(), "discarded"),
                    core::OutboxState::Rejected => words(subject.as_deref(), "refused"),
                    core::OutboxState::Sending => words(subject.as_deref(), "sending"),
                    _ if lapsed => words(subject.as_deref(), "waiting expired"),
                    _ if closed => words(subject.as_deref(), "closed for confirmation"),
                    _ => words(subject.as_deref(), "waiting for confirmation"),
                };
                return Some(said);
            }
            stagecoach_types::OutboxKind::Event => {
                let title = match &contents {
                    Some(crate::confirmation::Sealed::Event(p)) => Some(title(p)),
                    _ => None,
                };
                let said = match r.state {
                    core::OutboxState::Confirmed => event_words(title.as_deref(), "confirmed"),
                    core::OutboxState::Unverified => {
                        event_words(title.as_deref(), "confirmed, outcome unverified")
                    }
                    core::OutboxState::Discarded => event_words(title.as_deref(), "discarded"),
                    core::OutboxState::Rejected => event_words(title.as_deref(), "refused"),
                    core::OutboxState::Sending => event_words(title.as_deref(), "being confirmed"),
                    _ if lapsed => event_words(title.as_deref(), "waiting expired"),
                    _ if closed => event_words(title.as_deref(), "closed for confirmation"),
                    _ => event_words(title.as_deref(), "waiting for confirmation"),
                };
                return Some(said);
            }
        }
    }
    None
}

fn recent_sets(store: &dyn Store, subject: &str) -> Result<RecentSets, FunctionError> {
    let rows = failed(store.changes(None, subject))?;
    let mut outbox = Vec::new();
    let mut sets: Vec<RecentSet> = Vec::new();
    for row in rows {
        let (id, at) = match &row {
            core::ChangeRecord::Move(m) => (m.set_id.as_deref(), Some(m.at)),
            core::ChangeRecord::Calendar(c) => (c.set_id.as_deref(), c.at),
            core::ChangeRecord::Outbox(r) => (Some(r.set_id.as_str()), Some(r.at)),
        };
        if let Some(id) = id {
            if let Some(entry) = sets.iter_mut().find(|s| s.set_id == id) {
                entry.at = entry.at.max(at);
                entry.records.push(row.clone());
            } else if sets.len() < 20 {
                sets.push(RecentSet {
                    set_id: id.to_owned(),
                    label: None,
                    at,
                    records: vec![row.clone()],
                });
            }
        }
        if let core::ChangeRecord::Outbox(row) = row {
            outbox.push(row);
        }
    }
    let now = chrono::Utc::now().timestamp();
    let mut availability = std::collections::HashMap::new();
    let mut pending = Vec::new();
    for row in outbox
        .iter()
        .rev()
        .filter(|r| r.state == core::OutboxState::Pending && r.expires > now)
    {
        let closed = match availability.entry(&row.set_id) {
            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                *entry.insert(failed(store.set_is_closed(&row.set_id))?)
            }
        };
        if !closed {
            pending.push(PendingRef {
                pending_id: row.id.clone(),
                set_id: row.set_id.clone(),
                expires_at: row.expires,
            });
        }
    }
    for entry in &mut sets {
        let closed = availability.get(&entry.set_id).copied().unwrap_or(false);
        entry.label = set_label(&entry.records, closed);
    }
    Ok(RecentSets {
        sets: sets
            .into_iter()
            .map(|s| SetRef {
                set_id: s.set_id,
                label: s.label,
                at: s.at,
            })
            .collect(),
        pending,
        instructions: "Call changes({set_id}) for details or act({action:'undo',set_id}) to undo."
            .into(),
    })
}
fn is_applied_calendar(c: &core::calendar::CalendarChange) -> bool {
    !c.rejected
        && matches!(
            c.mutation,
            Some(core::calendar::CalendarMutation::Applied { .. })
        )
}

fn claimed_matter_steps(rows: &[core::ChangeRecord]) -> std::collections::HashSet<i64> {
    rows.iter()
        .filter_map(|r| match r {
            core::ChangeRecord::Calendar(c) => match &c.undo {
                Some(core::calendar::CalendarUndo::Matter { steps, .. }) => Some(steps),
                _ => None,
            },
            _ => None,
        })
        .flatten()
        .copied()
        .collect()
}

fn change_set(
    mail: &Mutex<Box<dyn MailBackend + Send>>,
    store: &dyn Store,
    set: &str,
    subject: &str,
) -> Result<ChangeSet, FunctionError> {
    let all_rows = failed(store.changes(Some(set), subject))?;
    let claimed = claimed_matter_steps(&all_rows);
    let needs_mail = all_rows.iter().any(|row| {
        matches!(
            row,
            core::ChangeRecord::Move(m)
                if m.set_id.as_deref() == Some(set) && m.state == MoveState::Rejected
        )
    });
    let mut records = Vec::new();
    let mut calendar = Vec::new();
    let mut outbox = Vec::new();
    if needs_mail {
        let mail = failed(mail.lock())?;
        for row in all_rows {
            match row {
                core::ChangeRecord::Move(m) if m.set_id.as_deref() == Some(set) => {
                    records.push(move_item(&**mail, m)?)
                }
                core::ChangeRecord::Calendar(c) if c.set_id.as_deref() == Some(set) => {
                    if c.matter_edit && claimed.contains(&c.id) && is_applied_calendar(&c) {
                        continue;
                    }
                    calendar.push(crate::calendar::public_change(c))
                }
                core::ChangeRecord::Outbox(r) => outbox.push(r),
                _ => (),
            }
        }
    } else {
        for row in all_rows {
            match row {
                core::ChangeRecord::Move(m) if m.set_id.as_deref() == Some(set) => {
                    let outcome = match m.state {
                        MoveState::Executed => ItemState::Done,
                        MoveState::Intent | MoveState::Unverified => ItemState::Uncertain,
                        MoveState::Rejected => unreachable!("handled in needs_mail branch"),
                    };
                    records.push(MoveItem {
                        record: m,
                        outcome,
                        reason: None,
                    });
                }
                core::ChangeRecord::Calendar(c) if c.set_id.as_deref() == Some(set) => {
                    if c.matter_edit && claimed.contains(&c.id) && is_applied_calendar(&c) {
                        continue;
                    }
                    calendar.push(crate::calendar::public_change(c))
                }
                core::ChangeRecord::Outbox(r) => outbox.push(r),
                _ => (),
            }
        }
    }
    // Judge expiry after the mail lookups, so a slow lookup cannot show an expired send as pending.
    let now = chrono::Utc::now().timestamp();
    let closed = !outbox.is_empty() && failed(store.set_is_closed(set))?;
    let items = outbox
        .iter()
        .map(|r| MailWorkflow::show_record(r, now, closed))
        .collect::<Result<Vec<_>, _>>()?;
    let incomplete = records
        .iter()
        .any(|m| matches!(m.record.state, MoveState::Intent | MoveState::Unverified))
        || calendar.iter().any(|c| c.incomplete)
        || items.iter().any(|v| v.incomplete);
    Ok(ChangeSet {
        memory_pending: None,
        set_id: set.into(),
        changes: records,
        calendar,
        items,
        incomplete,
        undo_instructions: "Call act({action:'undo',set_id}). Read by key and current folder for full mail details. Uncertain sends are never replayed.".into(),
        undo_note: None,
        undo_stop: None,
    })
}

/// Prepared sends and event changes that wait for this subject, oldest first. A row whose set
/// was closed for undo, or whose confirmation lapsed, no longer waits.
fn pending_confirmations(
    store: &dyn Store,
    subject: &str,
    now: i64,
) -> Result<Vec<PendingRef>, FunctionError> {
    Ok(failed(store.pending_outbox(None, subject, now))?
        .into_iter()
        .map(|row| PendingRef {
            pending_id: row.id,
            set_id: row.set_id,
            expires_at: row.expires,
        })
        .collect())
}
/// The groups of `status` in the order a person meets them. The first four ask something of
/// the person; `waiting` and freshly arrived mail do not.
const GROUPS: [&str; 6] = [
    "todos",
    "event_reviews",
    "unsure",
    "unjudgeable",
    "waiting",
    "pending_classification",
];
/// Rows of `pending` on the wire: enough to jump to what waits, never a second list to read.
const PENDING_ROWS: usize = 5;
/// What a pending event review says, in words the person can act on.
fn review_text(review: &core::mail_event::EventReview, more: usize) -> String {
    let what = match review.reason.as_str() {
        "unconfirmed" => "Event not confirmed yet",
        "attendees" => "Event with attendees",
        "reschedule" => "Rescheduled event",
        "cancellation" => "Cancelled event",
        _ => "Event time missing or invalid",
    };
    let rest = if more > 0 {
        format!("; {more} more events to review")
    } else {
        String::new()
    };
    format!("{what}: {} at {}{rest}", review.title, review.start)
}
/// What the stored verdict recommends for a mail that waits in `status`. Nothing when the
/// verdict cannot be trusted to file the mail: an unread attachment, or a mail no classifier
/// has judged or could not judge. A mail with a pending event review is only ever suggested
/// as a to-do: filing it would file the question its candidate asks.
fn suggestion(
    body: Option<&core::VerdictBody>,
    auto_move: &core::AutoMove,
    todo_available: bool,
    reviewed: bool,
) -> Option<Suggestion> {
    let core::VerdictBody::Judged {
        kind,
        folder,
        suggest_delete,
        next_step,
        attachment_unread,
        ..
    } = body?
    else {
        return None;
    };
    if *attachment_unread {
        return None;
    }
    let folder: Option<String> = folder.clone();
    match kind {
        // A to-do is suggested only where mail can become one.
        core::Kind::UserAction if todo_available => Some(Suggestion {
            action: SuggestedAction::Todo,
            folder: None,
            reason: (!next_step.is_empty()).then(|| next_step.clone()),
        }),
        core::Kind::Waiting => None,
        // Mail that cannot become a to-do here is still the person's step; nothing is suggested.
        core::Kind::UserAction => None,
        _ if reviewed => None,
        core::Kind::Reference | core::Kind::OptionalReading => Some(Suggestion {
            action: if *suggest_delete && folder.is_none() {
                SuggestedAction::Trash
            } else if folder.is_some() {
                SuggestedAction::Move
            } else {
                SuggestedAction::Archive
            },
            folder: folder.filter(|f| auto_move.folders.contains(f)),
            reason: None,
        }),
    }
}
/// Newest first by the date the sender wrote (unknown dates last), ties by key: the order a
/// mailbox shows, not an order of internal identities.
fn newest_first(items: &mut [StatusItem]) {
    items.sort_by(|a, b| {
        stagecoach_sync::time::epoch(&b.envelope.date)
            .cmp(&stagecoach_sync::time::epoch(&a.envelope.date))
            .then_with(|| a.envelope.key.cmp(&b.envelope.key))
    });
}

/// What `status` needs to know about the deployment and the caller.
struct StatusScope<'a> {
    auto_move: &'a core::AutoMove,
    scorer_enabled: bool,
    folders: &'a [String],
    todo_available: bool,
    subject: &'a str,
}

fn status(
    inbox: Vec<core::Envelope>,
    store: &dyn Store,
    scope: &StatusScope<'_>,
    input: &StatusInput,
) -> Result<StatusOutput, FunctionError> {
    let StatusScope {
        auto_move,
        scorer_enabled,
        folders,
        todo_available,
        subject,
    } = *scope;
    let listed = input.group.as_deref();
    if listed.is_some_and(|group| !GROUPS.contains(&group)) {
        return Err(FunctionError::InvalidArguments);
    }
    let limit = input.limit.unwrap_or(usize::MAX);
    let mut reviews: std::collections::BTreeMap<core::MailKey, Vec<core::mail_event::EventReview>> =
        Default::default();
    for review in failed(stagecoach_store::event_reviews(store))? {
        reviews.entry(review.key.clone()).or_default().push(review);
    }
    let mut output = StatusOutput {
        inbox_total: inbox.len(),
        needs_you: 0,
        counts: Default::default(),
        decisions: Default::default(),
        // The configured move targets: one list wherever mail is shown (`search` and `read`
        // carry the same source), never the backend's whole mailbox naming Inbox or Trash.
        folders: folders.to_vec(),
        todo_available,
        todos: vec![],
        waiting: vec![],
        unsure: vec![],
        unjudgeable: vec![],
        pending_classification: vec![],
        event_reviews: vec![],
        pending: Vec::new(),
        last_run: failed(store.get_setting(stagecoach_sync::health::LAST_RUN))?,
        open_intents: failed(store.open_intents())?,
    };
    let records = failed(store.matters())?;
    let delivered: std::collections::HashSet<_> = records
        .iter()
        .filter(|r| {
            r.matter.state != core::matter::State::Open
                || (r.cache.todo.is_some() && r.question.is_none())
        })
        .flat_map(|r| r.matter.mails.iter().map(|m| m.key.clone()))
        .collect();
    let mut open_questions = 0;
    for record in &records {
        if record.matter.state == core::matter::State::Open && record.question.is_some() {
            open_questions += 1;
        }
    }
    for envelope in inbox {
        let verdict = failed(store.verdict(&envelope.key))?;
        let decision = stagecoach_sync::rules::decide(stagecoach_sync::rules::Input {
            flagged: envelope.flagged,
            seen: envelope.seen,
            hands_off: failed(store.is_hands_off(&envelope.key))?,
            event_review: reviews.contains_key(&envelope.key),
            verdict: verdict.as_ref().map(|v| &v.body),
            auto_move,
            score: if scorer_enabled {
                verdict
                    .as_ref()
                    .and_then(|v| v.score)
                    .map_or(core::Score::Failing, core::Score::Ok)
            } else {
                core::Score::Disabled
            },
        });
        let body = verdict.as_ref().map(|v| &v.body);
        let review = reviews.get(&envelope.key);
        let (items, reason): (&mut Vec<StatusItem>, String) = if let Some(waiting) = review {
            (
                &mut output.event_reviews,
                review_text(&waiting[0], waiting.len() - 1),
            )
        } else {
            match body {
                Some(core::VerdictBody::Judged {
                    kind: core::Kind::UserAction | core::Kind::Waiting,
                    ..
                }) if delivered.contains(&envelope.key) => continue,
                None => (
                    &mut output.pending_classification,
                    "No verdict; classification is pending.".into(),
                ),
                Some(core::VerdictBody::Unjudgeable { error, .. }) => {
                    (&mut output.unjudgeable, error.clone())
                }
                Some(core::VerdictBody::Judged {
                    kind: core::Kind::UserAction,
                    next_step,
                    ..
                }) => (&mut output.todos, next_step.clone()),
                Some(core::VerdictBody::Judged {
                    kind: core::Kind::Waiting,
                    next_step,
                    ..
                }) => (&mut output.waiting, next_step.clone()),
                Some(core::VerdictBody::Judged {
                    attachment_unread: true,
                    ..
                }) => (
                    &mut output.unsure,
                    "An attachment could not be read; review this mail.".into(),
                ),
                Some(core::VerdictBody::Judged { .. })
                    if matches!(
                        decision,
                        core::Decision::Stay {
                            reason: core::StayReason::MaybeTodo | core::StayReason::Unsure
                        }
                    ) =>
                {
                    (
                        &mut output.unsure,
                        "Stored second opinion requires review or is unavailable.".into(),
                    )
                }
                _ => continue,
            }
        };
        items.push(StatusItem {
            envelope,
            reason,
            suggestion: suggestion(body, auto_move, todo_available, review.is_some()),
            review: review.map(|waiting| ReviewRef {
                title: waiting[0].title.clone(),
                start: waiting[0].start.clone(),
                end: waiting[0].end.clone(),
                reason: waiting[0].reason.clone(),
                more: waiting.len() - 1,
            }),
        });
    }
    for (name, items) in [
        ("todos", &mut output.todos),
        ("event_reviews", &mut output.event_reviews),
        ("unsure", &mut output.unsure),
        ("unjudgeable", &mut output.unjudgeable),
        ("waiting", &mut output.waiting),
        ("pending_classification", &mut output.pending_classification),
    ] {
        newest_first(items);
        let total = items.len();
        output.counts.insert(name.into(), total);
        if listed.is_some_and(|group| group != name) || limit == 0 {
            items.clear();
        } else {
            items.truncate(limit);
        }
        if name != "waiting" && name != "pending_classification" {
            output.needs_you += total;
            output.decisions.insert(name.into(), total);
        }
    }
    let pending = pending_confirmations(store, subject, chrono::Utc::now().timestamp())?;
    output
        .decisions
        .insert("pending_confirmations".into(), pending.len());
    output.needs_you += pending.len();
    output.pending = pending.into_iter().take(PENDING_ROWS).collect();
    output
        .decisions
        .insert("open_questions".into(), open_questions);
    output.needs_you += open_questions;
    output
        .counts
        .insert("open_intents".into(), output.open_intents.len());
    Ok(output)
}

#[cfg(test)]
#[path = "../tests/unit/matter_correction.rs"]
mod matter_correction_tests;

#[cfg(test)]
#[path = "../tests/unit/concurrency.rs"]
mod concurrency_tests;
