#![allow(dead_code)]
use stagecoach_journal::testing::FakeMail;
use stagecoach_store::SqliteStore;
use stagecoach_sync::run::{sync, Config, Deps, Report};
use stagecoach_types::anyhow_free::{Result, StoreError};
use stagecoach_types::*;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;

pub fn envelope(id: usize) -> Envelope {
    Envelope {
        key: MailKey(id.to_string()),
        at: Location {
            folder: INBOX.into(),
            id: id.to_string(),
        },
        from_name: String::new(),
        from_addr: "sender@example.test".into(),
        subject: id.to_string(),
        date: "2026-11-15T00:00:00Z".into(),
        seen: true,
        flagged: false,
        has_attachment: false,
    }
}
pub fn good() -> VerdictBody {
    VerdictBody::Judged {
        kind: Kind::Reference,
        folder: None,
        content_class: "merchant_promotion".into(),
        suggest_delete: false,
        next_step: String::new(),
        deadline: None,
        events: vec![],
        attachment_unread: false,
    }
}
pub fn stored(id: usize, body: VerdictBody) -> Verdict {
    Verdict {
        score: None,
        key: envelope(id).key,
        body,
        model: "fake".into(),
        policy: "p1".into(),
        at: 0,
    }
}
pub struct Mem {
    pub inner: SqliteStore,
    pub writes: Cell<usize>,
    pub fail: Cell<bool>,
    pub fail_write: Cell<bool>,
    pub fail_corrections: Cell<bool>,
    pub fail_hands: Cell<bool>,
    pub write_lock: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub require_write_lock: Cell<bool>,
    pub correction_calls: RefCell<Vec<usize>>,
    pub verdict_calls: Cell<usize>,
    pub verdicts_calls: Cell<usize>,
    pub is_hands_off_calls: Cell<usize>,
    pub hands_off_keys_calls: Cell<usize>,
    pub force_single_key_batch_fallback: Cell<bool>,
}
impl Default for Mem {
    fn default() -> Self {
        Self {
            inner: SqliteStore::in_memory().unwrap(),
            writes: Default::default(),
            fail: Default::default(),
            fail_write: Default::default(),
            fail_corrections: Default::default(),
            fail_hands: Default::default(),
            write_lock: Default::default(),
            require_write_lock: Default::default(),
            correction_calls: Default::default(),
            verdict_calls: Default::default(),
            verdicts_calls: Default::default(),
            is_hands_off_calls: Default::default(),
            hands_off_keys_calls: Default::default(),
            force_single_key_batch_fallback: Default::default(),
        }
    }
}
impl Store for Mem {
    fn matter_deliveries(&self) -> stagecoach_types::anyhow_free::Result<Vec<matter::Delivery>> {
        self.inner.matter_deliveries()
    }
    fn claim_matter_delivery(
        &self,
        id: &str,
        space: &str,
    ) -> stagecoach_types::anyhow_free::Result<bool> {
        self.inner.claim_matter_delivery(id, space)
    }
    fn finish_matter_delivery(
        &self,
        delivery: &matter::Delivery,
        space: &str,
        pointer: &str,
    ) -> stagecoach_types::anyhow_free::Result<()> {
        self.inner.finish_matter_delivery(delivery, space, pointer)
    }
    fn publish_judgment(&self, v: &Verdict, input: Option<&Message>) -> Result<()> {
        if self.require_write_lock.get() {
            assert!(self.write_lock.load(std::sync::atomic::Ordering::SeqCst));
        }
        if self.fail_write.get() {
            return Err(StoreError("write failed".into()));
        }
        self.writes.set(self.writes.get() + 1);
        self.inner.publish_judgment(v, input)
    }
    fn matter_mail_location(
        &self,
        key: &MailKey,
    ) -> stagecoach_types::anyhow_free::Result<Option<MoveRecord>> {
        self.inner.matter_mail_location(key)
    }
    fn matter_inputs(&self) -> stagecoach_types::anyhow_free::Result<Vec<MatterInput>> {
        self.inner.matter_inputs()
    }
    fn finish_matter_mail(&self, key: &MailKey) -> stagecoach_types::anyhow_free::Result<()> {
        self.inner.finish_matter_mail(key)
    }
    fn commit_matter_changes(
        &self,
        uid: &str,
        record: Option<&matter::Record>,
        change: &calendar::CalendarChange,
        settled: &[i64],
    ) -> stagecoach_types::anyhow_free::Result<calendar::CalendarChange> {
        self.inner
            .commit_matter_changes(uid, record, change, settled)
    }
    fn matters(&self) -> stagecoach_types::anyhow_free::Result<Vec<matter::Record>> {
        self.inner.matters()
    }
    fn matter(&self, uid: &str) -> stagecoach_types::anyhow_free::Result<Option<matter::Record>> {
        self.inner.matter(uid)
    }
    fn matter_census(&self) -> stagecoach_types::anyhow_free::Result<matter::MatterCensus> {
        self.inner.matter_census()
    }
    fn publish_matter_census(
        &self,
        records: &[matter::Record],
        calendars: &std::collections::BTreeSet<String>,
    ) -> stagecoach_types::anyhow_free::Result<()> {
        self.inner.publish_matter_census(records, calendars)
    }
    fn confirm_matter_step(
        &self,
        change: &calendar::CalendarChange,
    ) -> stagecoach_types::anyhow_free::Result<()> {
        self.inner.confirm_matter_step(change)
    }
    fn mem_lock(&self) -> stagecoach_types::anyhow_free::Result<Box<dyn Send>> {
        self.inner.mem_lock()
    }
    fn changes(
        &self,
        set_id: Option<&str>,
        subject: &str,
    ) -> stagecoach_types::anyhow_free::Result<Vec<stagecoach_types::ChangeRecord>> {
        self.inner.changes(set_id, subject)
    }
    fn pending_outbox(
        &self,
        set_id: Option<&str>,
        subject: &str,
        now: i64,
    ) -> stagecoach_types::anyhow_free::Result<Vec<stagecoach_types::PendingOutbox>> {
        self.inner.pending_outbox(set_id, subject, now)
    }
    fn recent_set_summaries(
        &self,
        subject: &str,
    ) -> stagecoach_types::anyhow_free::Result<Vec<stagecoach_types::RecentSetSummary>> {
        self.inner.recent_set_summaries(subject)
    }
    fn set_move_status(
        &self,
        set_id: &str,
    ) -> stagecoach_types::anyhow_free::Result<stagecoach_types::SetMoveStatus> {
        self.inner.set_move_status(set_id)
    }

    fn finish_outbox(
        &self,
        id: &str,
        expected: stagecoach_types::OutboxState,
        state: stagecoach_types::OutboxState,
        backend_id: Option<&str>,
        result: Option<&str>,
    ) -> stagecoach_types::anyhow_free::Result<()> {
        self.inner
            .finish_outbox(id, expected, state, backend_id, result)
    }

    fn claim_outbox(
        &self,
        id: &str,
        subject: &str,
        token_hash: &[u8],
        now: i64,
        state: stagecoach_types::OutboxState,
    ) -> stagecoach_types::anyhow_free::Result<bool> {
        self.inner.claim_outbox(id, subject, token_hash, now, state)
    }

    fn list_outbox(
        &self,
        set_id: Option<&str>,
        subject: &str,
    ) -> stagecoach_types::anyhow_free::Result<Vec<stagecoach_types::OutboxRecord>> {
        self.inner.list_outbox(set_id, subject)
    }

    fn outbox(
        &self,
        id: &str,
    ) -> stagecoach_types::anyhow_free::Result<Option<stagecoach_types::OutboxRecord>> {
        self.inner.outbox(id)
    }

    fn sent_header(
        &self,
        key: &stagecoach_types::MailKey,
    ) -> stagecoach_types::anyhow_free::Result<Option<stagecoach_types::Message>> {
        self.inner.sent_header(key)
    }
    fn cache_sent_header(
        &self,
        header: &stagecoach_types::Message,
    ) -> stagecoach_types::anyhow_free::Result<()> {
        self.inner.cache_sent_header(header)
    }
    fn cache_sent_headers(
        &self,
        headers: &[stagecoach_types::Message],
    ) -> stagecoach_types::anyhow_free::Result<()> {
        self.inner.cache_sent_headers(headers)
    }
    fn has_sent_receipt(
        &self,
        uid: &str,
        key: &stagecoach_types::MailKey,
    ) -> stagecoach_types::anyhow_free::Result<bool> {
        self.inner.has_sent_receipt(uid, key)
    }
    fn close_set(
        &self,
        set: &str,
        subject: &str,
        at: i64,
    ) -> stagecoach_types::anyhow_free::Result<()> {
        self.inner.close_set(set, subject, at)
    }
    fn set_is_closed(&self, set: &str) -> stagecoach_types::anyhow_free::Result<bool> {
        self.inner.set_is_closed(set)
    }
    fn insert_outbox(
        &self,
        record: &stagecoach_types::OutboxRecord,
    ) -> stagecoach_types::anyhow_free::Result<()> {
        self.inner.insert_outbox(record)
    }

    fn replace_pending_mail(
        &self,
        original: &str,
        token_hash: &[u8],
        now: i64,
        replacement: &stagecoach_types::OutboxRecord,
    ) -> stagecoach_types::anyhow_free::Result<()> {
        self.inner
            .replace_pending_mail(original, token_hash, now, replacement)
    }

    fn begin_calendar(
        &self,
        change: &stagecoach_types::calendar::CalendarChange,
    ) -> stagecoach_types::anyhow_free::Result<i64> {
        self.inner.begin_calendar(change)
    }

    fn finish_calendar(
        &self,
        change: &stagecoach_types::calendar::CalendarChange,
    ) -> stagecoach_types::anyhow_free::Result<()> {
        self.inner.finish_calendar(change)
    }

    fn calendar_change(
        &self,
        id: i64,
    ) -> stagecoach_types::anyhow_free::Result<Option<stagecoach_types::calendar::CalendarChange>>
    {
        self.inner.calendar_change(id)
    }

    fn calendar_changes(
        &self,
    ) -> stagecoach_types::anyhow_free::Result<Vec<stagecoach_types::calendar::CalendarChange>>
    {
        self.inner.calendar_changes()
    }

    fn pending_calendar_changes(
        &self,
    ) -> stagecoach_types::anyhow_free::Result<Vec<stagecoach_types::calendar::CalendarChange>>
    {
        self.inner.pending_calendar_changes()
    }

    fn calendar_changes_in_set_after(
        &self,
        set_id: &str,
        after_id: i64,
    ) -> stagecoach_types::anyhow_free::Result<Vec<stagecoach_types::calendar::CalendarChange>>
    {
        self.inner.calendar_changes_in_set_after(set_id, after_id)
    }

    fn latest_calendar_create(
        &self,
        calendar: &str,
        uid: &str,
    ) -> stagecoach_types::anyhow_free::Result<Option<stagecoach_types::calendar::CalendarChange>>
    {
        self.inner.latest_calendar_create(calendar, uid)
    }

    fn calendar_changes_by_ids(
        &self,
        ids: &[i64],
    ) -> stagecoach_types::anyhow_free::Result<Vec<stagecoach_types::calendar::CalendarChange>>
    {
        self.inner.calendar_changes_by_ids(ids)
    }

    fn transfer_calendar_changes(
        &self,
    ) -> stagecoach_types::anyhow_free::Result<Vec<stagecoach_types::calendar::CalendarChange>>
    {
        self.inner.transfer_calendar_changes()
    }

    fn committed_matter_step_ids(
        &self,
        step_ids: &[i64],
    ) -> stagecoach_types::anyhow_free::Result<std::collections::BTreeSet<i64>> {
        self.inner.committed_matter_step_ids(step_ids)
    }

    fn reversed_calendar_change_ids(
        &self,
        ids: &[i64],
    ) -> stagecoach_types::anyhow_free::Result<std::collections::BTreeSet<i64>> {
        self.inner.reversed_calendar_change_ids(ids)
    }

    fn matter_history_calendar_changes(
        &self,
        revisions: &[stagecoach_types::calendar::TodoRevision],
    ) -> stagecoach_types::anyhow_free::Result<Vec<stagecoach_types::calendar::CalendarChange>>
    {
        self.inner.matter_history_calendar_changes(revisions)
    }

    fn get_setting(&self, key: &str) -> Result<Option<String>> {
        self.inner.get_setting(key)
    }
    fn put_setting(&self, key: &str, value: &str) -> Result<()> {
        if self.require_write_lock.get() {
            assert!(self.write_lock.load(std::sync::atomic::Ordering::SeqCst));
        }
        self.inner.put_setting(key, value)
    }

    fn verdict(&self, key: &MailKey) -> Result<Option<Verdict>> {
        self.verdict_calls.set(self.verdict_calls.get() + 1);
        if self.fail.get() {
            return Err(StoreError("fake read failure".into()));
        }
        self.inner.verdict(key)
    }
    fn verdicts(&self, keys: &[MailKey]) -> Result<std::collections::HashMap<MailKey, Verdict>> {
        self.verdicts_calls.set(self.verdicts_calls.get() + 1);
        if self.fail.get() {
            return Err(StoreError("fake read failure".into()));
        }
        if self.force_single_key_batch_fallback.get() {
            let mut out = std::collections::HashMap::new();
            for key in keys {
                if let Some(v) = self.verdict(key)? {
                    out.insert(key.clone(), v);
                }
            }
            return Ok(out);
        }
        self.inner.verdicts(keys)
    }
    fn put_verdict(&self, v: &Verdict) -> Result<()> {
        self.publish_judgment(v, None)
    }
    fn unjudgeable(&self) -> Result<Vec<Verdict>> {
        self.inner.unjudgeable()
    }
    fn is_hands_off(&self, key: &MailKey) -> Result<bool> {
        self.is_hands_off_calls
            .set(self.is_hands_off_calls.get() + 1);
        if self.fail_hands.get() {
            return Err(StoreError("hands-off lookup failed".into()));
        }
        self.inner.is_hands_off(key)
    }
    fn hands_off_keys(&self, keys: &[MailKey]) -> Result<std::collections::HashSet<MailKey>> {
        self.hands_off_keys_calls
            .set(self.hands_off_keys_calls.get() + 1);
        if self.fail_hands.get() {
            return Err(StoreError("hands-off lookup failed".into()));
        }
        if self.force_single_key_batch_fallback.get() {
            let mut out = std::collections::HashSet::new();
            for key in keys {
                if self.is_hands_off(key)? {
                    out.insert(key.clone());
                }
            }
            return Ok(out);
        }
        self.inner.hands_off_keys(keys)
    }
    fn set_hands_off(&self, key: &MailKey, at: i64) -> Result<()> {
        self.inner.set_hands_off(key, at)
    }
    fn recent_corrections(&self, k: usize) -> Result<Vec<Correction>> {
        if self.fail_corrections.get() {
            return Err(StoreError("corrections lookup failed".into()));
        }
        self.correction_calls.borrow_mut().push(k);
        self.inner.recent_corrections(k)
    }
    fn begin_move(
        &self,
        intent: stagecoach_types::MoveIntent<'_>,
        reverses: Option<i64>,
    ) -> Result<i64> {
        self.inner.begin_move(intent, reverses)
    }
    fn finish_move(&self, id: i64, state: MoveState) -> Result<()> {
        self.inner.finish_move(id, state)
    }
    fn open_intents(&self) -> Result<Vec<MoveRecord>> {
        self.inner.open_intents()
    }
    fn get_move(&self, id: i64) -> Result<Option<MoveRecord>> {
        self.inner.get_move(id)
    }
    fn last_move(&self, key: &MailKey) -> Result<Option<MoveRecord>> {
        self.inner.last_move(key)
    }
    fn record_rejected(&self, intent: stagecoach_types::MoveIntent<'_>) -> Result<i64> {
        self.inner.record_rejected(intent)
    }
    fn recent_moves(&self, n: usize) -> Result<Vec<MoveRecord>> {
        self.inner.recent_moves(n)
    }
    fn lock(&self) -> Result<Box<dyn Send>> {
        use std::sync::atomic::Ordering;
        struct Guard(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        // Model a bounded lock acquisition failure without sleeps or threads.
        if self.write_lock.swap(true, Ordering::SeqCst) {
            return Err(StoreError("shared write lock busy; retry sync".into()));
        }
        Ok(Box::new((
            Guard(self.write_lock.clone()),
            self.inner.lock()?,
        )))
    }
}
pub struct Mail {
    pub inner: FakeMail,
    pub duplicate_census: Cell<bool>,
    pub list_failure: Cell<bool>,
    pub read_service: Cell<bool>,
    pub read_missing: Cell<bool>,
    pub unread_attachment: Cell<bool>,
    pub relocate: Cell<bool>,
    pub unflag_after_list: Cell<bool>,
    pub wrong_identity: Cell<bool>,
    /// Mail ids whose read fails with this error, per message.
    pub read_errors: RefCell<std::collections::HashMap<String, fn() -> BackendError>>,
    pub reads: RefCell<Vec<Location>>,
    pub moves: Moves,
}
impl Mail {
    pub fn update(&self, id: usize, change: impl FnOnce(&mut Envelope)) {
        let at = self.inner.find(INBOX, &envelope(id).key).unwrap().unwrap();
        let mut message = self.inner.remove(&at).unwrap();
        change(&mut message.envelope);
        self.inner.insert(message);
    }
}
impl MailBackend for Mail {
    fn save_draft(&self, mail: &MailComposition) -> std::result::Result<SavedDraft, BackendError> {
        self.inner.save_draft(mail)
    }

    fn delete_draft(&self, draft: &SavedDraft) -> std::result::Result<(), BackendError> {
        self.inner.delete_draft(draft)
    }

    fn send(&self, mail: &MailComposition) -> std::result::Result<(), BackendError> {
        self.inner.send(mail)
    }

    fn search(
        &self,
        folder: &str,
        query: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Envelope>, BackendError> {
        self.inner.search(folder, query, limit)
    }

    fn list(&self, folder: &str, limit: usize) -> std::result::Result<Vec<Envelope>, BackendError> {
        if folder != INBOX {
            return self.inner.list(folder, limit);
        }
        if self.list_failure.get() {
            return Err(BackendError::Service("list down".into()));
        }
        let mut census = self.inner.list(folder, limit)?;
        if self.duplicate_census.get() {
            census.extend(census.first().cloned());
        }
        if self.relocate.replace(false) {
            for mail in &census {
                self.update(mail.key.0.parse().unwrap(), |e| {
                    e.at.id = format!("new-{}", e.at.id)
                });
            }
        }
        if self.unflag_after_list.replace(false) {
            for mail in &census {
                self.update(mail.key.0.parse().unwrap(), |e| e.flagged = false);
            }
        }
        Ok(census)
    }
    fn read(&self, at: &Location) -> std::result::Result<Message, BackendError> {
        self.reads.borrow_mut().push(at.clone());
        if self.read_service.get() {
            return Err(BackendError::Service("read down".into()));
        }
        if self.read_missing.get() {
            return Err(BackendError::NotFound("gone".into()));
        }
        if let Some(error) = self.read_errors.borrow().get(&at.id) {
            return Err(error());
        }
        Ok(Message {
            envelope: if self.wrong_identity.get() {
                envelope(999)
            } else {
                self.inner.read(at)?.envelope
            },
            list_id: None,
            in_reply_to: Vec::new(),
            references: Vec::new(),
            body_text: "body".into(),
            attachments: if self.unread_attachment.get() {
                vec![Attachment {
                    filename: "file".into(),
                    content_type: "application/pdf".into(),
                    text: None,
                }]
            } else {
                vec![]
            },
        })
    }
    fn find(
        &self,
        folder: &str,
        key: &MailKey,
    ) -> std::result::Result<Option<Location>, BackendError> {
        self.inner.find(folder, key)
    }
    fn move_mail(&self, at: &Location, to: &str) -> std::result::Result<(), BackendError> {
        self.moves.calls.borrow_mut().push((
            self.inner.read(at)?.envelope.key,
            at.folder.clone(),
            to.into(),
        ));
        if self.moves.fail.get() {
            return Err(BackendError::Other("scripted move refused".into()));
        }
        self.inner.move_mail(at, to)
    }
    fn folders(&self) -> std::result::Result<Vec<String>, BackendError> {
        self.inner.folders()
    }
}
#[derive(Default)]
pub struct Classifier {
    pub calls: RefCell<Vec<MailKey>>,
    pub poison: RefCell<HashSet<MailKey>>,
    pub failure: RefCell<Option<JudgeError>>,
    pub policy: RefCell<String>,
    pub model: RefCell<String>,
    pub service_after: Cell<Option<usize>>,
}
impl Judge for Classifier {
    fn judge(&self, m: &Message, _: &[Correction]) -> std::result::Result<VerdictBody, JudgeError> {
        self.calls.borrow_mut().push(m.envelope.key.clone());
        if let Some(error) = self.failure.borrow_mut().take() {
            Err(error)
        } else if self
            .service_after
            .get()
            .is_some_and(|n| self.calls.borrow().len() > n)
        {
            Err(JudgeError::Service("classifier down".into()))
        } else if self.poison.borrow().contains(&m.envelope.key) {
            Err(JudgeError::Mail("invalid twice".into()))
        } else {
            Ok(good())
        }
    }
    fn model(&self) -> String {
        self.model.borrow().clone()
    }
    fn policy_hash(&self) -> String {
        self.policy.borrow().clone()
    }
}
pub struct SecondOpinion(pub Cell<Score>);
impl Scorer for SecondOpinion {
    fn score(&self, _: &Message) -> Score {
        self.0.get()
    }
}
#[derive(Default)]
pub struct Alerts(pub RefCell<Vec<(String, String)>>);
impl Notify for Alerts {
    fn notify(&self, title: &str, body: &str) {
        self.0.borrow_mut().push((title.into(), body.into()));
    }
}
#[derive(Default)]
pub struct Moves {
    pub calls: RefCell<Vec<(MailKey, String, String)>>,
    pub fail: Cell<bool>,
}
pub struct Fixture {
    pub mail: Mail,
    pub store: Mem,
    pub judge: Classifier,
    pub scorer: SecondOpinion,
    pub notify: Alerts,
    pub cfg: Config,
}
impl Fixture {
    pub fn new(n: usize) -> Self {
        Self {
            mail: Mail {
                inner: FakeMail::new((0..n).map(|id| Message {
                    envelope: envelope(id),
                    list_id: None,
                    in_reply_to: Vec::new(),
                    references: Vec::new(),
                    body_text: "body".into(),
                    attachments: vec![],
                })),
                duplicate_census: Cell::new(false),
                list_failure: Cell::new(false),
                read_service: Cell::new(false),
                read_missing: Cell::new(false),
                unread_attachment: Cell::new(false),
                relocate: Cell::new(false),
                unflag_after_list: Cell::new(false),
                wrong_identity: Cell::new(false),
                read_errors: RefCell::default(),
                reads: RefCell::new(vec![]),
                moves: Moves::default(),
            },
            store: Mem::default(),
            judge: Classifier {
                policy: RefCell::new("p1".into()),
                model: RefCell::new("fake".into()),
                ..Default::default()
            },
            scorer: SecondOpinion(Cell::new(Score::Ok(0.1))),
            notify: Alerts::default(),
            cfg: Config {
                now: 1794700800,
                ..Config::default()
            },
        }
    }
    pub fn run(&self, dry: bool) -> Report {
        self.run_with(&self.judge, dry)
    }
    /// The same pass under another classifier.
    pub fn run_with(&self, judge: &dyn Judge, dry: bool) -> Report {
        sync(
            Deps {
                mail: &self.mail,
                store: &self.store,
                judge,
                scorer: &self.scorer,
                notify: &self.notify,
                mover: stagecoach_journal::Mover::new(
                    &self.mail,
                    &self.store,
                    self.cfg.auto_move.folders.iter().cloned(),
                ),
            },
            &self.cfg,
            dry,
        )
    }
}

pub struct ScriptMail<'a> {
    pub mail: &'a Mail,
    pub before_list: &'a dyn Fn(),
    pub before_move: &'a dyn Fn(),
}
impl MailBackend for ScriptMail<'_> {
    fn save_draft(&self, m: &MailComposition) -> std::result::Result<SavedDraft, BackendError> {
        self.mail.save_draft(m)
    }
    fn delete_draft(&self, d: &SavedDraft) -> std::result::Result<(), BackendError> {
        self.mail.delete_draft(d)
    }
    fn send(&self, m: &MailComposition) -> std::result::Result<(), BackendError> {
        self.mail.send(m)
    }
    fn search(
        &self,
        f: &str,
        q: &str,
        n: usize,
    ) -> std::result::Result<Vec<Envelope>, BackendError> {
        self.mail.search(f, q, n)
    }
    fn list(&self, f: &str, n: usize) -> std::result::Result<Vec<Envelope>, BackendError> {
        (self.before_list)();
        self.mail.list(f, n)
    }
    fn read(&self, at: &Location) -> std::result::Result<Message, BackendError> {
        self.mail.read(at)
    }
    fn find(&self, f: &str, k: &MailKey) -> std::result::Result<Option<Location>, BackendError> {
        self.mail.find(f, k)
    }
    fn move_mail(&self, at: &Location, to: &str) -> std::result::Result<(), BackendError> {
        (self.before_move)();
        self.mail.move_mail(at, to)
    }
    fn folders(&self) -> std::result::Result<Vec<String>, BackendError> {
        self.mail.folders()
    }
}
