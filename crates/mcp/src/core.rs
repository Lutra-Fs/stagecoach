//! Synchronous capabilities. Every durable handle is explicit and independent of sessions.
use crate::{confirmation::MailWorkflow, registry::*};
use serde::Serialize;
use serde_json::Value;
use stagecoach_mover::Mover;
use stagecoach_types::{self as core, calendar::Component, MailBackend, Store};
use std::sync::Mutex;

#[derive(Clone, Default)]
pub struct Ctx {
    pub subject: String,
    pub set_id: String,
}
impl Ctx {
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            set_id: crate::confirmation::new_id(),
        }
    }
}
pub struct Core {
    output_scope: String,
    state: Mutex<(Box<dyn MailBackend + Send>, Box<dyn Store + Send>)>,
    folders: Vec<String>,
    calendar: Option<crate::calendar::Backend>,
    calendar_timezone: String,
    auto_move: core::AutoMove,
    scorer_enabled: bool,
    /// [calendar] todo_list: where mail becomes a to-do. None disables the action.
    todo_list: Option<String>,
    /// [calendar] waiting_list: where waiting mail becomes a to-do. Falls back to todo_list.
    waiting_list: Option<String>,
    groups: stagecoach_matters::live::ListGroups,
    /// [calendar] mail_link: template with {key} and {folder}, written into the to-do's
    /// description. None omits the link.
    mail_link: Option<String>,
    matters: Option<stagecoach_matters::mem::Config>,
    owner_addresses: Vec<String>,
}
fn failed<T, E>(r: Result<T, E>) -> Result<T, FunctionError> {
    r.map_err(|_| FunctionError::OperationFailed)
}
fn value(v: impl Serialize) -> Result<Value, FunctionError> {
    failed(serde_json::to_value(v))
}
fn reconcile_before_write(mover: &Mover<'_>) -> Result<(), FunctionError> {
    let reconciled = failed(mover.reconcile())?;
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
        store: impl Store + Send + 'static,
        folders: Vec<String>,
    ) -> Self {
        Self {
            output_scope: crate::confirmation::new_id(),
            state: Mutex::new((Box::new(mail), Box::new(store))),
            folders,
            calendar: None,
            calendar_timezone: "UTC".into(),
            auto_move: Default::default(),
            scorer_enabled: false,
            todo_list: None,
            waiting_list: None,
            groups: Default::default(),
            mail_link: None,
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
        self.calendar.is_some() && self.todo_list.is_some()
    }
    pub fn with_policy(mut self, policy: core::AutoMove, scorer_enabled: bool) -> Self {
        self.auto_move = policy;
        self.scorer_enabled = scorer_enabled;
        self
    }
    pub fn with_list_groups(mut self, groups: stagecoach_matters::live::ListGroups) -> Self {
        self.groups = groups;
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
    /// Configure where mail becomes a to-do and how the message is linked. Both lists are
    /// calendar *names* resolved against `calendar.calendars` at write time, so a renamed
    /// calendar fails loudly instead of writing into an id guessed at startup.
    pub fn with_todo_lists(
        mut self,
        todo_list: Option<String>,
        waiting_list: Option<String>,
        mail_link: Option<String>,
    ) -> Self {
        self.todo_list = todo_list.filter(|n| !n.trim().is_empty());
        self.waiting_list = waiting_list.filter(|n| !n.trim().is_empty());
        self.mail_link = mail_link.filter(|t| !t.trim().is_empty());
        self
    }
    pub fn status(&self, input: StatusInput) -> Result<Value, FunctionError> {
        let state = failed(self.state.lock())?;
        status(
            &*state.0,
            &*state.1,
            &self.auto_move,
            self.scorer_enabled,
            &self.folders,
            self.todo_available(),
            input,
        )
    }
    pub fn search(&self, input: SearchInput) -> Result<Value, FunctionError> {
        if !(1..=100).contains(&input.limit) || input.folder.trim().is_empty() {
            return Err(FunctionError::InvalidArguments);
        }
        let offset = offset(input.cursor.as_deref())?;
        let count = offset
            .checked_add(input.limit + 1)
            .filter(|n| *n <= 10000)
            .ok_or(FunctionError::InvalidArguments)?;
        let state = failed(self.state.lock())?;
        let rows = failed(state.0.search(&input.folder, &input.query, count))?;
        let more = rows.len() > offset + input.limit;
        let output = SearchOutput {
            envelopes: rows.into_iter().skip(offset).take(input.limit).collect(),
            cursor: more.then(|| (offset + input.limit).to_string()),
            folders: self.folders.clone(),
        };
        value(output)
    }
    pub fn read(&self, input: ReadInput) -> Result<Value, FunctionError> {
        let part = offset(input.part.as_deref())?;
        let state = failed(self.state.lock())?;
        let key = core::MailKey(input.key);
        let at =
            failed(state.0.find(&input.folder, &key))?.ok_or(FunctionError::OperationFailed)?;
        let message = failed(state.0.read(&at))?;
        if message.envelope.key != key || message.envelope.at != at {
            return Err(FunctionError::OperationFailed);
        }
        if part > message.body_text.len() || !message.body_text.is_char_boundary(part) {
            return Err(FunctionError::InvalidArguments);
        }
        let end = message.body_text.len();
        value(MailOutput {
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
    pub fn folders(&self) -> Result<Value, FunctionError> {
        let s = failed(self.state.lock())?;
        value(FoldersOutput {
            folders: failed(s.0.folders())?,
        })
    }
    pub fn calendar(&self, name: &str, args: Value, ctx: &Ctx) -> Result<Value, FunctionError> {
        if matches!(
            name,
            "calendar.create" | "calendar.update" | "calendar.delete"
        ) {
            return self.calendar_write(name, args, ctx).and_then(value);
        }
        let s = failed(self.state.lock())?;
        crate::calendar::call(
            self.calendar.as_ref(),
            &self.calendar_timezone,
            &*s.1,
            name,
            args,
            self.matters.is_some(),
            &crate::calendar::Lists {
                groups: self.groups.clone(),
                todo: self.todo_list.clone(),
                waiting: self.waiting_list.clone(),
                mail_link: self.mail_link.clone(),
            },
        )
    }
    pub(crate) fn calendar_write(
        &self,
        name: &str,
        args: Value,
        ctx: &Ctx,
    ) -> Result<crate::calendar::CalendarWriteOutput, FunctionError> {
        let s = failed(self.state.lock())?;
        let workflow = MailWorkflow {
            store: &*s.1,
            writer: &*s.0,
        };
        crate::calendar::call_write(self.calendar.as_ref(), &*s.1, name, args, &workflow, ctx)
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
        let s = failed(self.state.lock())?;
        MailWorkflow {
            store: &*s.1,
            writer: &*s.0,
        }
        .draft(&ctx.subject, &ctx.set_id, parse(args)?)
    }
    pub fn send(&self, args: Value, ctx: &Ctx) -> Result<Value, FunctionError> {
        self.send_receipt(args, ctx).and_then(value)
    }
    pub(crate) fn send_receipt(
        &self,
        args: Value,
        ctx: &Ctx,
    ) -> Result<PendingOutput, FunctionError> {
        let s = failed(self.state.lock())?;
        MailWorkflow {
            store: &*s.1,
            writer: &*s.0,
        }
        .pending(
            &ctx.subject,
            &ctx.set_id,
            parse(args)?,
            chrono::Utc::now().timestamp(),
        )
    }
    pub fn confirmation_preview(
        &self,
        subject: &str,
        id: &str,
    ) -> Result<(Value, String), FunctionError> {
        let s = failed(self.state.lock())?;
        MailWorkflow {
            store: &*s.1,
            writer: &*s.0,
        }
        .confirmation_preview(subject, id, chrono::Utc::now().timestamp())
    }
    pub fn apply(&self, args: Value, ctx: &Ctx) -> Result<Value, FunctionError> {
        self.apply_receipt(args, ctx).and_then(value)
    }
    pub(crate) fn apply_receipt(
        &self,
        args: Value,
        ctx: &Ctx,
    ) -> Result<PendingOutput, FunctionError> {
        let s = failed(self.state.lock())?;
        MailWorkflow {
            store: &*s.1,
            writer: &*s.0,
        }
        .apply(
            &ctx.subject,
            parse(args)?,
            chrono::Utc::now().timestamp(),
            |write, set| crate::calendar::confirm(self.calendar.as_ref(), &*s.1, write, set),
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
        let s = failed(self.state.lock())?;
        if let Some(id) = input.pending_id {
            let row = failed(s.1.outbox(&id))?
                .filter(|r| {
                    r.subject == ctx.subject && Some(r.set_id.as_str()) == input.set_id.as_deref()
                })
                .ok_or(FunctionError::InvalidArguments)?;
            let item = MailWorkflow::show_record(&row, chrono::Utc::now().timestamp())?;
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
            Some(id) => change_set(&*s.0, &*s.1, &id, &ctx.subject).map(ChangesOutput::Set),
            None => recent_sets(&*s.1, &ctx.subject).map(ChangesOutput::Recent),
        }
    }
    pub(crate) fn remaining_run_capacity(&self, ctx: &Ctx) -> Result<usize, FunctionError> {
        let state = failed(self.state.lock())?;
        let read_set = || failed(state.1.changes(Some(&ctx.set_id), &ctx.subject));
        let mut rows = read_set()?;
        // A lost move reply may already have changed the mailbox. Resolve the intent
        // before the next write can spend its slot.
        if rows.iter().any(
            |row| matches!(row, core::ChangeRecord::Move(m) if m.state == core::MoveState::Intent),
        ) {
            reconcile_before_write(&Mover::new(
                &*state.0,
                &*state.1,
                self.folders.iter().cloned(),
            ))?;
            rows = read_set()?;
        }
        // An ambiguous move in this run's set halts the run, also after a caught error.
        if rows.iter().any(
            |row| matches!(row, core::ChangeRecord::Move(m) if m.state == core::MoveState::Unverified),
        ) {
            return Err(FunctionError::OperationFailed);
        }
        let undoable = rows.iter().filter(|row| undoable(row)).count();
        // Keep a slot for each pending to-do that a calendar census can still verify.
        let pending = rows
            .iter()
            .filter(|row| {
                matches!(row, core::ChangeRecord::Calendar(c)
            if !c.rejected && c.undone_by.is_none() && c.undo.is_none()
                && !matches!(c.mutation, Some(core::calendar::CalendarMutation::Applied { .. }))
                && c.proposed.as_ref().is_some_and(|s| s.event.component == Component::Todo))
            })
            .count();
        Ok(core::SET_CAPACITY.saturating_sub(undoable + pending))
    }
    pub fn act(&self, input: ActInput, ctx: &Ctx) -> Result<Value, FunctionError> {
        self.act_receipt(input, ctx).and_then(ChangeSet::into_value)
    }
    pub fn act_receipt(&self, input: ActInput, ctx: &Ctx) -> Result<ChangeSet, FunctionError> {
        let s = failed(self.state.lock())?;
        let (mail, store) = (&*s.0, &*s.1);
        let mover =
            Mover::new(mail, store, self.folders.iter().cloned()).with_set(Some(&ctx.set_id), None);
        reconcile_before_write(&mover)?;
        let mut incomplete = false;
        let mut memory_pending = false;
        let mut reasons = std::collections::BTreeMap::new();
        // An undo walk's own words: where it stopped (naming the set that holds the
        // blocking item) and what could not be taken back. This call only; never stored.
        let mut stops: Vec<(String, String)> = Vec::new();
        let mut irreversible: Vec<String> = Vec::new();
        let mut undo_note = String::new();
        let mut undo_stop: Option<String> = None;
        match input {
            ActInput::Archive { keys, folder }
            | ActInput::Move {
                keys,
                folder,
                to: _,
            } if keys.is_empty() || folder.trim().is_empty() => {
                return Err(FunctionError::InvalidArguments)
            }
            ActInput::Todo { key, folder, .. }
                if key.trim().is_empty() || folder.trim().is_empty() =>
            {
                return Err(FunctionError::InvalidArguments)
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
                return Err(FunctionError::InvalidArguments)
            }
            ActInput::Archive { keys, folder } => {
                incomplete = move_batch(
                    mail,
                    store,
                    &self.folders,
                    keys,
                    &folder,
                    core::ARCHIVE,
                    ctx,
                    &mut reasons,
                )?;
            }
            ActInput::Move { keys, folder, to } => {
                incomplete = move_batch(
                    mail,
                    store,
                    &self.folders,
                    keys,
                    &folder,
                    &to,
                    ctx,
                    &mut reasons,
                )?;
            }
            ActInput::AnswerMatter {
                uid,
                question_id,
                answer,
            } => {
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
                let mut session = stagecoach_matters::live::Session::open_groups(
                    &**backend,
                    store,
                    self.todo_list.as_deref().unwrap_or_default(),
                    self.waiting_list.as_deref().unwrap_or_default(),
                    &self.groups,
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
            ActInput::Todo { key, folder, due } => {
                let lists = crate::calendar::Lists {
                    groups: self.groups.clone(),
                    todo: self.todo_list.clone(),
                    waiting: self.waiting_list.clone(),
                    mail_link: self.mail_link.clone(),
                };
                let created = crate::calendar::mail_todo(
                    self.calendar.as_ref(),
                    &MailWorkflow {
                        store,
                        writer: mail,
                    },
                    crate::calendar::MailTodo { key, folder, due },
                    &lists,
                    self.matters
                        .as_ref()
                        .map(|_| self.owner_addresses.as_slice()),
                    &self.calendar_timezone,
                    ctx,
                )?;
                // A refused or unconfirmed create is an incomplete batch, exactly as a
                // refused move is: the result's calendar rows carry the reason.
                incomplete |= created;
            }
            ActInput::CompleteTodo {
                calendar,
                id,
                expected_revision,
            } => {
                let result = crate::calendar::complete_todo(
                    self.calendar.as_ref(),
                    store,
                    crate::calendar::CompleteInput {
                        calendar,
                        id,
                        expected_revision,
                        status: crate::calendar::TodoStatus::Completed,
                        completed_at: None,
                    },
                    &MailWorkflow {
                        store,
                        writer: mail,
                    },
                    ctx,
                )?;
                incomplete |= result.incomplete();
            }
            ActInput::Undo { set_id } => {
                let walked = undo_walk(
                    self.calendar.as_ref(),
                    self.todo_list
                        .as_deref()
                        .map(|action| (action, self.waiting_list.as_deref().unwrap_or(action))),
                    &self.groups,
                    mail,
                    store,
                    &self.folders,
                    &set_id,
                    ctx,
                )?;
                // An irreversible item does not stop the walk, but the call is still
                // incomplete: something in this set could not be taken back.
                incomplete |= !walked.complete || !walked.irreversible.is_empty();
                if let Some(stop) = walked.stop {
                    stops.push((stop, set_id));
                }
                irreversible.extend(walked.irreversible);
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
        let mut result = change_set(mail, store, &ctx.set_id, &ctx.subject)?;
        result.memory_pending = memory_pending.then_some(true);
        result.incomplete |= incomplete;
        for item in &mut result.changes {
            item.reason = reasons.remove(&item.record.id);
        }
        if !undo_note.is_empty() {
            result.undo_note = Some(undo_note);
            result.undo_stop = undo_stop;
        }
        Ok(result)
    }
}
/// One undo walk. The set's records are replayed backwards: whatever was done is reversed,
/// what is still pending is discarded, what is already undone is skipped, and the first item
/// whose outcome cannot be established stops the walk with the rest untouched. The order is
/// the store's creation order (newest first), so dependencies between kinds undo correctly
/// by construction: a draft moved after it was saved is restored before it is deleted.
struct Walk {
    /// Every item was walked without an uncertain or refused step.
    complete: bool,
    /// The first uncertain item, said with a durable identity, or None.
    stop: Option<String>,
    /// Final items that cannot be taken back (a send that went out, an attendee write).
    /// Reported, but they do not stop the walk.
    irreversible: Vec<String>,
}
/// Name one change record with what a person can act on: the mail key for a move, the
/// outbox id for a prepared item, the event title for a calendar change. Never a row id
/// alone; ids are not how a person finds mail.
fn identity(row: &core::ChangeRecord) -> String {
    match row {
        core::ChangeRecord::Move(m) => format!("mail {}", m.key.0),
        core::ChangeRecord::Outbox(r) => format!("item {}", r.id),
        core::ChangeRecord::Calendar(c) => {
            let snapshot = c.proposed.as_ref().or(c.before.as_ref());
            let title = snapshot.map(|s| s.event.title.clone()).unwrap_or_default();
            let kind = if snapshot.is_some_and(|s| s.event.component == Component::Todo) {
                "to-do"
            } else {
                "calendar"
            };
            format!("{kind} {title}")
        }
    }
}
// Both run and undo charge only records the undo walk can act on.
pub(crate) fn undoable(row: &core::ChangeRecord) -> bool {
    match row {
        core::ChangeRecord::Move(m) => {
            m.state == core::MoveState::Executed && m.undone_by.is_none()
        }
        // Only actionable reversals count: a refused, already-undone or snapshot-less
        // calendar change is not something this walk can reverse.
        core::ChangeRecord::Calendar(c) => !c.rejected && c.undone_by.is_none() && c.undo.is_some(),
        core::ChangeRecord::Outbox(r) => {
            let state = stagecoach_mover::OutboxState::parse(&r.state);
            matches!(state, Some(stagecoach_mover::OutboxState::Pending))
                || (r.kind == "draft"
                    && matches!(state, Some(stagecoach_mover::OutboxState::Saved)))
        }
    }
}
fn undo_walk(
    calendar: Option<&crate::calendar::Backend>,
    lists: Option<(&str, &str)>,
    groups: &stagecoach_matters::live::ListGroups,
    mail: &dyn MailBackend,
    store: &dyn Store,
    folders: &[String],
    set_id: &str,
    ctx: &Ctx,
) -> Result<Walk, FunctionError> {
    let workflow = MailWorkflow {
        store,
        writer: mail,
    };
    // Close the set before reading it: from here on no new confirmable outbox row can join
    // it (the store refuses), so an edit of a pending item in this set cannot land a fresh
    // confirmable replacement after this walk. Rows that committed earlier are in the
    // snapshot below and get discarded by it. Durable, so it holds across processes.
    let lock = failed(store.lock())?;
    failed(stagecoach_mover::close_set(
        store,
        set_id,
        &ctx.subject,
        chrono::Utc::now().timestamp(),
    ))?;
    let rows = failed(store.changes(Some(set_id), &ctx.subject))?;
    drop(lock);
    let todo_targets: Vec<_> = rows
        .iter()
        .filter_map(|r| match r {
            core::ChangeRecord::Calendar(c)
                if c.undone_by.is_none()
                    && c.undo.is_some()
                    && (c.operation == "matter"
                        || c.before
                            .iter()
                            .chain(&c.proposed)
                            .any(|s| s.event.component == core::calendar::Component::Todo)) =>
            {
                Some(&c.calendar)
            }
            _ => None,
        })
        .collect();
    if !todo_targets.is_empty() {
        let (action, waiting) = lists.ok_or_else(|| {
            FunctionError::CalendarRefused(
                "configure both matter lists before undoing this change".into(),
            )
        })?;
        let backend = calendar
            .ok_or(FunctionError::CalendarUnavailable)?
            .lock()
            .map_err(|_| FunctionError::CalendarFailed)?;
        let calendars = backend
            .calendars()
            .map_err(|_| FunctionError::CalendarFailed)?;
        let matter = rows.iter().any(|r| matches!(r, core::ChangeRecord::Calendar(c) if c.matter_edit || c.operation == "matter"));
        let scope: Vec<String> = if !matter && action == waiting {
            vec![stagecoach_matters::live::resolve_list(&calendars, action)
                .map_err(FunctionError::CalendarRefused)?]
        } else {
            groups
                .resolve(&calendars, action, waiting)
                .map_err(FunctionError::CalendarRefused)?
                .into_keys()
                .collect()
        };
        if todo_targets.iter().any(|id| !scope.contains(id)) {
            return Err(FunctionError::CalendarRefused(
                "matter set contains a to-do outside the configured lists".into(),
            ));
        }
    }
    if rows.iter().filter(|row| undoable(row)).count() > core::SET_CAPACITY {
        return Err(FunctionError::InvalidArguments);
    }
    // The word the note uses for the uncertain state of one row. A reversal that itself
    // never finished is still an uncertain outcome: the mail (or event) it touched may not
    // be back, so undoing its set must say so, not skip it as history.
    fn uncertain(kind: &str, what: &str) -> String {
        format!("the {kind} of {what} has an unverified outcome")
    }
    let mut stop: Option<String> = None;
    let mut irreversible: Vec<String> = Vec::new();
    if rows.iter().any(|r| matches!(r, core::ChangeRecord::Calendar(c) if c.operation == "matter" && c.undone_by.is_none())) {
        let (action, waiting) = lists.ok_or(FunctionError::CalendarUnavailable)?;
        let backend = calendar.ok_or(FunctionError::CalendarUnavailable)?.lock().map_err(|_| FunctionError::CalendarFailed)?;
        if let Err(reason) = stagecoach_matters::live::correct_set(&**backend, store, action, waiting, groups, set_id, &ctx.set_id) {
            return Ok(Walk { complete: false, stop: Some(reason), irreversible });
        }
    }
    for row in &rows {
        // One outcome per row. Ok = this row is settled and needs nothing. `Err(reason)`
        // = the walk stops here: this row's outcome cannot be established, or a reversal
        // it attempted was refused or itself became uncertain.
        let step: Result<(), String> = match row {
            core::ChangeRecord::Move(m) => {
                if m.undone_by.is_some() {
                    // Undone by a completed reversal: history, nothing to do.
                    Ok(())
                } else if m.state == core::MoveState::Rejected {
                    // Nothing was attempted; a refusal changed nothing.
                    Ok(())
                } else if m.reverses.is_some() {
                    // A reversal this set attempted earlier. Its own outcome decides:
                    // executed reversals are history, anything else is unresolved mail.
                    match m.state {
                        core::MoveState::Executed => Ok(()),
                        _ => Err(uncertain("reversal", &m.key.0)),
                    }
                } else {
                    match m.state {
                        core::MoveState::Executed => {
                            let mover = Mover::new(mail, store, folders.iter().cloned())
                                .with_set(Some(&ctx.set_id), None);
                            match mover.undo(m.id, "mcp") {
                                Ok(o) if o.state == core::MoveState::Executed => Ok(()),
                                _ => Err(format!("mail {} could not be moved back", m.key.0)),
                            }
                        }
                        // Intent/Unverified: the mail's place is unknown; a person must look.
                        _ => Err(uncertain("move", &m.key.0)),
                    }
                }
            }
            core::ChangeRecord::Calendar(c) => {
                let c =
                    failed(store.calendar_change(c.id))?.ok_or(FunctionError::CalendarFailed)?;
                if c.rejected {
                    Ok(())
                } else if c.undone_by.is_some() && c.reverses.is_none() {
                    // Undone by a completed reversal: history.
                    Ok(())
                } else if c.reverses.is_some() {
                    // A reversal this set attempted earlier: only a finished one is history.
                    match c.mutation {
                        Some(core::calendar::CalendarMutation::Applied { .. }) => Ok(()),
                        _ => Err(uncertain("calendar reversal", &identity(row))),
                    }
                } else if c.undone_by.is_some() {
                    Ok(())
                } else if c.transfer_matter.is_some() {
                    Err("transfer is unfinished; inspect both to-do lists".into())
                } else if c.undo.is_some() {
                    match crate::calendar::undo(calendar, store, c.id, &workflow, ctx) {
                        // A reversal that itself needs confirmation (attendees appeared on
                        // the restored event) did not happen yet: never record success.
                        Ok(crate::calendar::CalendarWriteOutput::Pending(_)) => Err(format!(
                            "the calendar change to {} now waits for your confirmation before it can be undone",
                            identity(row)
                        )),
                        Ok(crate::calendar::CalendarWriteOutput::Applied(v)) if v.rejected => Err(format!(
                            "the calendar change to {} was refused",
                            identity(row)
                        )),
                        Ok(v) if v.incomplete() => Err(uncertain(
                            "calendar reversal",
                            &identity(row),
                        )),
                        Ok(_) => Ok(()),
                        Err(_) => Err(format!(
                            "the calendar change to {} could not be undone",
                            identity(row)
                        )),
                    }
                } else if matches!(
                    c.mutation,
                    Some(core::calendar::CalendarMutation::Applied { .. })
                ) {
                    // Applied without a safe reversal (attendees were invited): final, cannot
                    // be taken back. Say so and keep walking; the rest is still reversible.
                    irreversible.push(format!(
                        "the calendar change to {} cannot be undone",
                        identity(row)
                    ));
                    Ok(())
                } else {
                    // Still unresolved, queued or unconfirmed: nothing safe to do, and its
                    // outcome is not known. Stop here; a person must look.
                    Err(format!(
                        "the calendar change to {} is unfinished or unconfirmed",
                        identity(row)
                    ))
                }
            }
            core::ChangeRecord::Outbox(r) => {
                let state = stagecoach_mover::OutboxState::parse(&r.state);
                let attempt = match state {
                    // Prepared but not done: discarding it is the reversal.
                    Some(stagecoach_mover::OutboxState::Pending) => {
                        Some(workflow.discard_pending(&ctx.subject, &r.id).is_ok())
                    }
                    Some(stagecoach_mover::OutboxState::Saved) if r.kind == "draft" => {
                        Some(workflow.undo_draft(&ctx.subject, &r.id).is_ok())
                    }
                    _ => None,
                };
                match attempt {
                    None => outbox_settled(r, &mut irreversible),
                    Some(true) => Ok(()),
                    // The reversal was refused: another connection may have settled the row
                    // after the snapshot (discarded, deleted, confirmed). Its outcome now
                    // decides, read again; one still waiting for this walk is a failure.
                    Some(false) => match store.outbox(&r.id).ok().flatten() {
                        Some(now) if now.state != r.state => {
                            outbox_settled(&now, &mut irreversible)
                        }
                        _ if r.kind == "draft" => {
                            Err(format!("the draft {} could not be deleted", r.id))
                        }
                        _ => Err(format!("the send {} could not be discarded", r.id)),
                    },
                }
            }
        };
        if let Err(reason) = step {
            stop = Some(reason);
            break;
        }
    }
    Ok(Walk {
        complete: stop.is_none(),
        stop,
        irreversible,
    })
}
/// The outcome of an outbox row in a state the walk does not act on: terminal rows are
/// history, a sent one is final (said, and the walk goes on), anything in flight stops the
/// walk because a person must look.
fn outbox_settled(r: &core::OutboxRecord, irreversible: &mut Vec<String>) -> Result<(), String> {
    use stagecoach_mover::OutboxState as S;
    match S::parse(&r.state) {
        Some(S::Deleted | S::Discarded | S::Rejected) => Ok(()),
        Some(S::Confirmed) => {
            irreversible.push(match crate::confirmation::sealed_contents(r) {
                Some(crate::confirmation::Sealed::Send(d)) if !d.subject.is_empty() => {
                    format!("“{}” was sent and cannot be unsent", d.subject)
                }
                _ => "a send in this set went out and cannot be unsent".into(),
            });
            Ok(())
        }
        Some(s) if s.is_submitted() => Err(format!("the send {} may already have gone out", r.id)),
        _ => Err(format!("the item {} has an unverified outcome", r.id)),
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
    Refused(stagecoach_mover::MoveOutcome),
    Failed,
}
impl From<stagecoach_mover::MoveError> for Authorization {
    fn from(_: stagecoach_mover::MoveError) -> Self {
        Self::Failed
    }
}
fn move_batch(
    mail: &dyn MailBackend,
    store: &dyn Store,
    folders: &[String],
    keys: Vec<String>,
    from: &str,
    to: &str,
    ctx: &Ctx,
    reasons: &mut std::collections::BTreeMap<i64, String>,
) -> Result<bool, FunctionError> {
    if keys.len() > stagecoach_types::SET_CAPACITY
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
                .map_err(stagecoach_mover::MoveError::from)?;
            let reason = if let Some(at) = &at {
                let message = mail.read(at).map_err(stagecoach_mover::MoveError::from)?;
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
                    .record_rejected(
                        &key,
                        from,
                        to,
                        "mcp",
                        chrono::Utc::now().timestamp(),
                        Some(&ctx.set_id),
                        label.as_deref(),
                    )
                    .map_err(stagecoach_mover::MoveError::from)?;
                return Err(Authorization::Refused(stagecoach_mover::MoveOutcome {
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
fn set_label(records: &[core::ChangeRecord]) -> Option<String> {
    let moves = records.iter().filter_map(|r| match r {
        core::ChangeRecord::Move(m) => Some(m),
        _ => None,
    });
    let calendar = records.iter().filter_map(|r| match r {
        core::ChangeRecord::Calendar(c) => Some(c),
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
    for c in calendar.clone() {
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
    for r in outbox.clone() {
        // The typed payload is decoded by the module that wrote it, and the label follows
        // the row's outcome; unreadable payloads fall back to plain words, never an id.
        let contents = crate::confirmation::sealed_contents(r);
        let now = chrono::Utc::now().timestamp();
        let lapsed = stagecoach_mover::OutboxState::parse(&r.state)
            == Some(stagecoach_mover::OutboxState::Pending)
            && r.expires <= now;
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
        match r.kind.as_str() {
            // A draft saved for the person: named by its own subject.
            "draft" => {
                let subject = match &contents {
                    Some(crate::confirmation::Sealed::Draft(d)) => Some(d.subject.clone()),
                    _ => None,
                };
                // An in-progress state (save or delete committed, backend answer never came)
                // never claims the draft exists — or is gone.
                return Some(
                    match stagecoach_mover::OutboxState::parse(&r.state)
                        .unwrap_or(stagecoach_mover::OutboxState::Saving)
                    {
                        stagecoach_mover::OutboxState::Saved => words(subject.as_deref(), "saved"),
                        stagecoach_mover::OutboxState::Deleted => {
                            words(subject.as_deref(), "deleted")
                        }
                        stagecoach_mover::OutboxState::Deleting => {
                            words(subject.as_deref(), "being deleted")
                        }
                        stagecoach_mover::OutboxState::Saving => {
                            words(subject.as_deref(), "being saved")
                        }
                        _ => words(subject.as_deref(), "saved, outcome unverified"),
                    },
                );
            }
            "send" => {
                let subject = match &contents {
                    Some(crate::confirmation::Sealed::Send(d)) => Some(d.subject.clone()),
                    _ => None,
                };
                let said = match stagecoach_mover::OutboxState::parse(&r.state) {
                    Some(stagecoach_mover::OutboxState::Confirmed) => {
                        words(subject.as_deref(), "sent")
                    }
                    Some(stagecoach_mover::OutboxState::Unverified) => {
                        words(subject.as_deref(), "sent, outcome unverified")
                    }
                    Some(stagecoach_mover::OutboxState::Discarded) => {
                        words(subject.as_deref(), "discarded")
                    }
                    Some(stagecoach_mover::OutboxState::Rejected) => {
                        words(subject.as_deref(), "refused")
                    }
                    Some(stagecoach_mover::OutboxState::Sending) => {
                        words(subject.as_deref(), "sending")
                    }
                    _ if lapsed => words(subject.as_deref(), "waiting expired"),
                    _ => words(subject.as_deref(), "waiting for confirmation"),
                };
                return Some(said);
            }
            "event" => {
                let title = match &contents {
                    Some(crate::confirmation::Sealed::Event(p)) => Some(title(p)),
                    _ => None,
                };
                let said = match stagecoach_mover::OutboxState::parse(&r.state) {
                    Some(stagecoach_mover::OutboxState::Confirmed) => {
                        event_words(title.as_deref(), "confirmed")
                    }
                    Some(stagecoach_mover::OutboxState::Unverified) => {
                        event_words(title.as_deref(), "confirmed, outcome unverified")
                    }
                    Some(stagecoach_mover::OutboxState::Discarded) => {
                        event_words(title.as_deref(), "discarded")
                    }
                    Some(stagecoach_mover::OutboxState::Rejected) => {
                        event_words(title.as_deref(), "refused")
                    }
                    Some(stagecoach_mover::OutboxState::Sending) => {
                        event_words(title.as_deref(), "being confirmed")
                    }
                    _ if lapsed => event_words(title.as_deref(), "waiting expired"),
                    _ => event_words(title.as_deref(), "waiting for confirmation"),
                };
                return Some(said);
            }
            _ => (),
        }
    }
    None
}

fn recent_sets(store: &dyn Store, subject: &str) -> Result<RecentSets, FunctionError> {
    let rows = failed(store.changes(None, subject))?;
    let mut outbox = Vec::new();
    let mut sets: Vec<RecentSet> = Vec::new();
    for row in rows {
        // `CalendarChange` carries no creation time in the typed contract; a calendar row
        // contributes its set membership but no timestamp.
        let (id, at) = match &row {
            core::ChangeRecord::Move(m) => (m.set_id.as_deref(), Some(m.at)),
            core::ChangeRecord::Calendar(c) => (c.set_id.as_deref(), None),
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
    for entry in sets.iter_mut() {
        if let Some(label) = set_label(&entry.records) {
            entry.label = Some(label);
        }
    }
    // The recent list names each set; the card offers a Review action for it.
    let pending: Vec<_> = outbox
        .iter()
        .rev()
        .filter(|r| {
            stagecoach_mover::OutboxState::parse(&r.state)
                == Some(stagecoach_mover::OutboxState::Pending)
                && r.expires > chrono::Utc::now().timestamp()
        })
        .map(|r| PendingRef {
            pending_id: r.id.clone(),
            set_id: r.set_id.clone(),
            expires_at: r.expires,
        })
        .collect();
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
fn change_set(
    mail: &dyn MailBackend,
    store: &dyn Store,
    set: &str,
    subject: &str,
) -> Result<ChangeSet, FunctionError> {
    let mut records = Vec::new();
    let mut calendar = Vec::new();
    let mut outbox = Vec::new();
    for row in failed(store.changes(Some(set), subject))? {
        match row {
            core::ChangeRecord::Move(m) if m.set_id.as_deref() == Some(set) => {
                records.push(move_item(mail, m)?)
            }
            core::ChangeRecord::Calendar(c) if c.set_id.as_deref() == Some(set) => {
                calendar.push(crate::calendar::public_change(c))
            }
            core::ChangeRecord::Outbox(r) => outbox.push(r),
            _ => (),
        }
    }
    // Judge expiry after the mail lookups, so a slow lookup cannot show an expired send as pending.
    let now = chrono::Utc::now().timestamp();
    let items = outbox
        .iter()
        .map(|r| MailWorkflow::show_record(r, now))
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

#[allow(clippy::too_many_arguments)]
fn status(
    mail: &dyn MailBackend,
    store: &dyn Store,
    auto_move: &core::AutoMove,
    scorer_enabled: bool,
    folders: &[String],
    todo_available: bool,
    input: StatusInput,
) -> Result<Value, FunctionError> {
    let inbox = failed(mail.list(core::INBOX, usize::MAX))?;
    let mut output = StatusOutput {
        total: inbox.len(),
        counts: Default::default(),
        cursors: Default::default(),
        truncated: false,
        // The configured move targets: one list wherever mail is shown (`search` and `read`
        // carry the same source), never the backend's whole mailbox naming Inbox or Trash.
        folders: folders.to_vec(),
        todo_available,
        todos: vec![],
        waiting: vec![],
        unsure: vec![],
        unjudgeable: vec![],
        last_run: failed(store.get_setting("last_run"))?,
        open_intents: failed(store.open_intents())?,
    };
    for envelope in inbox {
        let verdict = failed(store.verdict(&envelope.key))?;
        let decision = stagecoach_sync::rules::decide(stagecoach_sync::rules::Input {
            flagged: envelope.flagged,
            seen: envelope.seen,
            hands_off: failed(store.is_hands_off(&envelope.key))?,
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
        let (items, reason) = match verdict.map(|v| v.body) {
            None => (
                &mut output.unsure,
                "No verdict; classification is pending.".into(),
            ),
            Some(core::VerdictBody::Unjudgeable { error, .. }) => (&mut output.unjudgeable, error),
            Some(core::VerdictBody::Judged {
                kind: core::Kind::UserAction,
                next_step,
                ..
            }) => (&mut output.todos, next_step),
            Some(core::VerdictBody::Judged {
                kind: core::Kind::Waiting,
                next_step,
                ..
            }) => (&mut output.waiting, next_step),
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
        };
        items.push(StatusItem { envelope, reason });
    }
    let _ = input;
    for (name, items) in [
        ("todos", &mut output.todos),
        ("waiting", &mut output.waiting),
        ("unsure", &mut output.unsure),
        ("unjudgeable", &mut output.unjudgeable),
    ] {
        items.sort_by(|a, b| a.envelope.key.cmp(&b.envelope.key));
        output.counts.insert(name.into(), items.len());
    }
    output
        .counts
        .insert("open_intents".into(), output.open_intents.len());
    value(output)
}

#[cfg(test)]
#[path = "../tests/unit/matter_correction.rs"]
mod matter_correction_tests;
