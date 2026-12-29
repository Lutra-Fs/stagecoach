mod batch;
pub use batch::BatchOutcome;
use stagecoach_types::{anyhow_free::StoreError, *};
use std::{
    collections::HashSet,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("mail operation failed: {0}; reconcile open intents before retrying")]
    Backend(#[from] BackendError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveOutcome {
    pub move_id: Option<i64>,
    pub state: MoveState,
    pub reason: Option<String>,
}

pub struct Mover<'a> {
    pub mail: &'a dyn MailBackend,
    pub store: &'a dyn Store,
    allowed: HashSet<String>,
    /// Whether flagged mail may leave Inbox. Off for every automated caller: a flagged
    /// mail is the person's, and sync and watch never touch it. An explicit human request
    /// (the MCP `act` moves and their undo) turns it on for one mover.
    flagged: bool,
    /// Whether `undo_batch` stops at the first move it cannot reverse. The default keeps
    /// the rest untouched; a resilient undo reverses every independent move and journals
    /// each refusal instead.
    resilient_undo: bool,
    set_id: Option<&'a str>,
    label: Option<&'a str>,
}

enum Prepared {
    Ready(Location),
    Rejected(MoveOutcome),
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl<'a> Mover<'a> {
    /// Standard folders are always allowed; pass additional configured folders.
    pub fn new(
        mail: &'a dyn MailBackend,
        store: &'a dyn Store,
        folders: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        let mut allowed: HashSet<_> = [INBOX, ARCHIVE, TRASH]
            .into_iter()
            .map(String::from)
            .collect();
        allowed.extend(folders.into_iter().map(Into::into));
        Self {
            mail,
            store,
            allowed,
            flagged: false,
            resilient_undo: false,
            set_id: None,
            label: None,
        }
    }

    /// Let this mover take flagged mail out of Inbox. Only for a move a person asked for
    /// by key; never for sync, watch or any rule-driven caller.
    pub fn allow_flagged(mut self, yes: bool) -> Self {
        self.flagged = yes;
        self
    }

    /// Let this mover undo every independent move even after one is refused, instead of
    /// stopping at the first failure and leaving the rest untouched.
    pub fn resilient_undo(mut self, yes: bool) -> Self {
        self.resilient_undo = yes;
        self
    }

    /// Allow further destination and source folders on top of the standard and configured
    /// ones. The caller has checked they exist on the server (the MCP `act` moves accept any
    /// real folder a person names); the allowlist itself stays strict for automation.
    pub fn also_allow(mut self, folders: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.allowed.extend(folders.into_iter().map(Into::into));
        self
    }

    pub fn with_set(mut self, set_id: Option<&'a str>, label: Option<&'a str>) -> Self {
        self.set_id = set_id;
        self.label = label;
        self
    }

    pub fn move_mail(
        &self,
        key: &MailKey,
        from: &str,
        to: &str,
        via: &str,
    ) -> Result<MoveOutcome, MoveError> {
        let guard = OpLockGuard::acquire(self.store)?;
        self.move_locked(&guard, key, from, to, via, None, true)
    }

    /// Authorize under the same lock as the intent, mutation and verification.
    /// Use the callback's freshly resolved location; never acquire this lock in the callback.
    /// The callback must verify source identity and flags, and reject unauthorized moves.
    pub fn move_authorized<E: From<MoveError>>(
        &self,
        key: &MailKey,
        from: &str,
        to: &str,
        via: &str,
        authorize: &mut dyn FnMut() -> Result<Location, E>,
    ) -> Result<MoveOutcome, E> {
        let guard = OpLockGuard::acquire(self.store).map_err(MoveError::from)?;
        Self::require_reconciled(&guard)?;
        if !self.folder_allowed(from) || !self.folder_allowed(to) {
            return Ok(self.reject(&guard, key, from, to, via, NOT_ALLOWED)?);
        }
        if from == to {
            return Ok(self.reject(
                &guard,
                key,
                from,
                to,
                via,
                "source and destination are the same",
            )?);
        }
        if self.mail.find(to, key).map_err(MoveError::from)?.is_some() {
            return Ok(self.reject(
                &guard,
                key,
                from,
                to,
                via,
                "mail key already exists in destination; resolve the duplicate first",
            )?);
        }
        let authorized = authorize()?;
        if authorized.folder != from {
            return Ok(self.reject(
                &guard,
                key,
                from,
                to,
                via,
                "mail location changed during authorization; refresh the plan",
            )?);
        }
        Ok(self.execute(&guard, key, &authorized, to, via, None)?)
    }

    fn require_reconciled(store: &OpLockGuard<'_>) -> Result<(), MoveError> {
        if !store.open_intents()?.is_empty() {
            return Err(BackendError::Service(
                "pending moves need reconciliation; inspect status and retry".into(),
            )
            .into());
        }
        Ok(())
    }

    fn reject(
        &self,
        store: &OpLockGuard<'_>,
        key: &MailKey,
        from: &str,
        to: &str,
        via: &str,
        reason: &str,
    ) -> Result<MoveOutcome, MoveError> {
        Self::reject_intent(
            store,
            stagecoach_types::MoveIntent {
                key,
                from,
                to,
                via,
                at: now(),
                set_id: self.set_id,
                label: self.label,
            },
            reason,
        )
    }

    fn reject_intent(
        store: &OpLockGuard<'_>,
        intent: stagecoach_types::MoveIntent<'_>,
        reason: &str,
    ) -> Result<MoveOutcome, MoveError> {
        let id = store.record_rejected(intent)?;
        Ok(MoveOutcome {
            move_id: Some(id),
            state: MoveState::Rejected,
            reason: Some(reason.into()),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn move_locked(
        &self,
        store: &OpLockGuard<'_>,
        key: &MailKey,
        from: &str,
        to: &str,
        via: &str,
        reverses: Option<i64>,
        check_allowlist: bool,
    ) -> Result<MoveOutcome, MoveError> {
        match self.prepare(store, key, from, to, via, check_allowlist)? {
            Prepared::Ready(at) => self.execute(store, key, &at, to, via, reverses),
            Prepared::Rejected(outcome) => Ok(outcome),
        }
    }

    /// Whether a forward move may use this folder: standard, configured, or explicitly
    /// allowed for this mover. An undo does not consult this: see `prepare`.
    pub(super) fn folder_allowed(&self, folder: &str) -> bool {
        self.allowed.contains(folder)
    }

    /// `check_allowlist` is false only for the reversal of an executed move: its folders
    /// were real when it ran, and the mail goes back where it came from. A folder that has
    /// since vanished fails at the backend and is journaled like any refusal.
    fn prepare(
        &self,
        store: &OpLockGuard<'_>,
        key: &MailKey,
        from: &str,
        to: &str,
        via: &str,
        check_allowlist: bool,
    ) -> Result<Prepared, MoveError> {
        Self::require_reconciled(store)?;
        let reject = |reason| {
            self.reject(store, key, from, to, via, reason)
                .map(Prepared::Rejected)
        };
        if check_allowlist && (!self.folder_allowed(from) || !self.folder_allowed(to)) {
            return reject(NOT_ALLOWED);
        }
        if from == to {
            return reject("source and destination are the same");
        }
        let Some(envelope) = self.mail.find_envelope(from, key)? else {
            return reject("mail is absent from the planned source; refresh the plan");
        };
        if from == INBOX && envelope.flagged && !self.flagged {
            return reject(FLAGGED);
        }
        // A duplicate durable key in the destination cannot prove that this copy moved.
        if self.mail.find(to, key)?.is_some() {
            return reject("mail key already exists in destination; resolve the duplicate first");
        }
        Ok(Prepared::Ready(envelope.at))
    }

    fn execute(
        &self,
        store: &OpLockGuard<'_>,
        key: &MailKey,
        at: &Location,
        to: &str,
        via: &str,
        reverses: Option<i64>,
    ) -> Result<MoveOutcome, MoveError> {
        let from = &at.folder;
        let id = store.begin_move(
            stagecoach_types::MoveIntent {
                key,
                from,
                to,
                via,
                at: now(),
                set_id: self.set_id,
                label: self.label,
            },
            reverses,
        )?;
        let result = self.mail.move_mail(at, to);
        // A service failure must remain loud. The committed intent records the uncertain outcome.
        if let Err(BackendError::Service(_)) = &result {
            return Err(result.unwrap_err().into());
        }
        let state = Self::locate(self.mail, key, from, to)?;
        store.finish_move(id, state)?;
        Ok(MoveOutcome {
            move_id: Some(id),
            state,
            reason: result.err().map(|e| e.to_string()).or_else(|| match state {
                MoveState::Rejected => {
                    Some("mail remains in source; refresh the plan before retrying".into())
                }
                MoveState::Unverified => {
                    Some("mail is in both folders or neither; inspect the mailbox".into())
                }
                _ => None,
            }),
        })
    }

    fn locate(
        mail: &dyn MailBackend,
        key: &MailKey,
        from: &str,
        to: &str,
    ) -> Result<MoveState, MoveError> {
        let source = mail.find(from, key)?.is_some();
        let destination = mail.find(to, key)?.is_some();
        Ok(match (source, destination) {
            (false, true) => MoveState::Executed,
            (true, false) => MoveState::Rejected,
            _ => MoveState::Unverified,
        })
    }

    /// Call at the start of each run, before planning or executing new moves.
    /// Does not retry a backend write. Read failures leave the intent open.
    pub fn reconcile(&self) -> Result<Vec<MoveOutcome>, MoveError> {
        Self::reconcile_locked(self.mail, &OpLockGuard::acquire(self.store)?)
    }

    /// Resolve locations for a dry run without closing any protective records.
    pub fn preview_reconcile(&self) -> Result<Vec<MoveOutcome>, MoveError> {
        Self::reconcile_inner(self.mail, &OpLockGuard::acquire(self.store)?, false)
    }

    /// Reconcile already recorded mail intents under the same lock as the caller's operation.
    pub fn reconcile_locked(
        mail: &dyn MailBackend,
        guard: &OpLockGuard<'_>,
    ) -> Result<Vec<MoveOutcome>, MoveError> {
        Self::reconcile_inner(mail, guard, true)
    }

    fn reconcile_inner(
        mail: &dyn MailBackend,
        guard: &OpLockGuard<'_>,
        persist: bool,
    ) -> Result<Vec<MoveOutcome>, MoveError> {
        let intents = guard.open_intents()?;
        if intents.is_empty() {
            return Ok(Vec::new());
        }
        if intents.len() == 1 {
            let intent = &intents[0];
            let state = Self::locate(mail, &intent.key, &intent.from, &intent.to)?;
            if persist {
                guard.finish_move(intent.id, state)?;
            }
            return Ok(vec![MoveOutcome {
                move_id: Some(intent.id),
                state,
                reason: (state == MoveState::Unverified)
                    .then(|| "mail is in both folders or neither; inspect the mailbox".into()),
            }]);
        }
        let wanted: HashSet<&MailKey> = intents.iter().map(|intent| &intent.key).collect();
        let mut snapshots = std::collections::HashMap::new();
        for intent in &intents {
            for folder in [&intent.from, &intent.to] {
                if !snapshots.contains_key(folder) {
                    snapshots.insert(folder.clone(), batch::snapshot(mail, folder, &wanted)?);
                }
            }
        }
        let mut outcomes = Vec::with_capacity(intents.len());
        for intent in intents {
            let source = &snapshots[&intent.from];
            let destination = &snapshots[&intent.to];
            let state = batch::classify_state(
                source.wanted.get(&intent.key),
                destination.wanted.get(&intent.key),
            );
            if persist {
                guard.finish_move(intent.id, state)?;
            }
            outcomes.push(MoveOutcome {
                move_id: Some(intent.id),
                state,
                reason: (state == MoveState::Unverified)
                    .then(|| "mail is in both folders or neither; inspect the mailbox".into()),
            });
        }
        Ok(outcomes)
    }

    pub fn undo(&self, move_id: i64, via: &str) -> Result<MoveOutcome, MoveError> {
        let guard = OpLockGuard::acquire(self.store)?;
        let Some(original) = guard.get_move(move_id)? else {
            return Ok(MoveOutcome {
                move_id: None,
                state: MoveState::Rejected,
                reason: Some(format!("move {move_id} does not exist")),
            });
        };
        if original.state != MoveState::Executed
            || original.undone_by.is_some()
            || guard
                .open_intents()?
                .iter()
                .any(|m| m.reverses == Some(move_id))
        {
            return self.reject(
                &guard,
                &original.key,
                &original.to,
                &original.from,
                via,
                "only an executed move that has not been undone can be undone",
            );
        }
        // Persist the person's request before the reverse move, so a crash cannot
        // expose returned inbox mail to another automatic tidy-up.
        if original.from == INBOX {
            guard.set_hands_off(&original.key, now())?;
        }
        self.move_locked(
            &guard,
            &original.key,
            &original.to,
            &original.from,
            via,
            Some(move_id),
            false,
        )
    }
}

pub(super) const NOT_ALLOWED: &str = "folder is not allowed; configure it before moving mail";
pub(super) const FLAGGED: &str = "flagged mail must stay in Inbox";
