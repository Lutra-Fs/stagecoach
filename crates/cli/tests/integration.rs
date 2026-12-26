use stagecoach_cli::DisabledScorer;
use stagecoach_journal::{
    testing::{FakeMail, MoveFault},
    Mover,
};
use stagecoach_store::SqliteStore;
use stagecoach_sync::run::{ActError, Config};
use stagecoach_sync::run_sync;
use stagecoach_types::*;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    panic::{catch_unwind, AssertUnwindSafe},
};

fn message(id: usize) -> Message {
    Message {
        envelope: Envelope {
            key: MailKey(format!("mail-{id}@example.test")),
            at: Location {
                folder: INBOX.into(),
                id: id.to_string(),
            },
            from_name: String::new(),
            from_addr: "sender@example.test".into(),
            subject: format!("Mail {id}"),
            date: "2026-11-15T00:00:00Z".into(),
            seen: true,
            flagged: false,
            has_attachment: false,
        },
        list_id: None,
        in_reply_to: Vec::new(),
        references: Vec::new(),
        body_text: "body".into(),
        attachments: vec![],
    }
}
fn body(kind: Kind, folder: Option<&str>) -> VerdictBody {
    VerdictBody::Judged {
        kind,
        folder: folder.map(String::from),
        content_class: "merchant_promotion".into(),
        suggest_delete: false,
        next_step: String::new(),
        deadline: None,
        events: vec![],
        attachment_unread: false,
    }
}
#[derive(Default)]
struct ScriptedJudge {
    replies: HashMap<MailKey, VerdictBody>,
    calls: Cell<usize>,
}
impl ScriptedJudge {
    fn new(replies: impl IntoIterator<Item = (usize, VerdictBody)>) -> Self {
        Self {
            replies: replies
                .into_iter()
                .map(|(id, body)| (message(id).envelope.key, body))
                .collect(),
            calls: Cell::new(0),
        }
    }
}
impl Judge for ScriptedJudge {
    fn judge(&self, mail: &Message, _: &[Correction]) -> Result<VerdictBody, JudgeError> {
        self.calls.set(self.calls.get() + 1);
        Ok(self.replies[&mail.envelope.key].clone())
    }
    fn model(&self) -> String {
        "scripted".into()
    }
    fn policy_hash(&self) -> String {
        "p1".into()
    }
}
#[derive(Default)]
struct Alerts(RefCell<Vec<String>>);
impl Notify for Alerts {
    fn notify(&self, title: &str, _: &str) {
        self.0.borrow_mut().push(title.into());
    }
}
fn cfg() -> Config {
    let mut cfg = Config {
        now: 1794700800,
        scorer_enabled: false,
        ..Config::default()
    };
    cfg.auto_move.folders.push("Finance".into());
    cfg
}

struct ReconciledMail<'a> {
    first: Cell<bool>,
    mail: &'a FakeMail,
    store: &'a dyn Store,
}
impl MailBackend for ReconciledMail<'_> {
    fn save_draft(&self, mail: &MailComposition) -> std::result::Result<SavedDraft, BackendError> {
        self.mail.save_draft(mail)
    }

    fn delete_draft(&self, draft: &SavedDraft) -> std::result::Result<(), BackendError> {
        self.mail.delete_draft(draft)
    }

    fn send(&self, mail: &MailComposition) -> std::result::Result<(), BackendError> {
        self.mail.send(mail)
    }

    fn search(
        &self,
        folder: &str,
        query: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Envelope>, BackendError> {
        self.mail.search(folder, query, limit)
    }

    fn list(&self, folder: &str, limit: usize) -> Result<Vec<Envelope>, BackendError> {
        assert!(
            !self.first.replace(false) || self.store.open_intents().unwrap().is_empty(),
            "reconcile before even listing Inbox"
        );
        self.mail.list(folder, limit)
    }
    fn read(&self, at: &Location) -> Result<Message, BackendError> {
        self.mail.read(at)
    }
    fn find(&self, folder: &str, key: &MailKey) -> Result<Option<Location>, BackendError> {
        self.mail.find(folder, key)
    }
    fn move_mail(&self, at: &Location, to: &str) -> Result<(), BackendError> {
        self.mail.move_mail(at, to)
    }
    fn folders(&self) -> Result<Vec<String>, BackendError> {
        self.mail.folders()
    }
}

/// The next sync recovers every interrupted or failed move before it lists the inbox, and only
/// then judges: a crash before the move rejects it and redoes it, a crash after it verifies it,
/// and a lost, copied or service-failed move blocks new work and alerts.
#[test]
fn second_sync_recovers_crash_boundaries_and_failed_moves_before_listing() {
    for (name, crash, fault, state, executed, exit, alerts) in [
        (
            "crash before the move",
            Some(0),
            None,
            MoveState::Rejected,
            1,
            0,
            0,
        ),
        (
            "crash after the move",
            Some(1),
            None,
            MoveState::Executed,
            0,
            0,
            0,
        ),
        (
            "crash before the finish",
            Some(2),
            None,
            MoveState::Executed,
            0,
            0,
            0,
        ),
        (
            "lost move",
            None,
            Some(MoveFault::Lose),
            MoveState::Unverified,
            0,
            1,
            1,
        ),
        (
            "copied move",
            None,
            Some(MoveFault::Copy),
            MoveState::Unverified,
            0,
            1,
            1,
        ),
        (
            "service failed before the move",
            None,
            Some(MoveFault::ServiceBefore),
            MoveState::Intent,
            0,
            1,
            1,
        ),
    ] {
        let mail = FakeMail::new([message(1)]);
        let store = SqliteStore::in_memory().unwrap();
        // After a crash the interrupted sync judged the mail once; a failed move must not be judged at all.
        let judge = if crash.is_some() {
            ScriptedJudge::new([(1, body(Kind::Reference, None))])
        } else {
            ScriptedJudge::default()
        };
        let intent = if let Some(boundary) = crash {
            match boundary {
                0 => mail.script(MoveFault::CrashBefore),
                1 => mail.script(MoveFault::CrashAfter),
                _ => mail.crash_before_finish(),
            }
            assert!(
                catch_unwind(AssertUnwindSafe(|| run_sync(
                    stagecoach_sync::Services {
                        mail: &mail,
                        store: &store,
                        judge: &judge,
                        scorer: &DisabledScorer,
                        notify: &Alerts::default()
                    },
                    &cfg(),
                    false,
                    &[]
                )))
                .is_err(),
                "{name}"
            );
            store.open_intents().unwrap().pop().unwrap()
        } else {
            let id = store
                .begin_move(
                    stagecoach_types::MoveIntent {
                        key: &message(1).envelope.key,
                        from: INBOX,
                        to: ARCHIVE,
                        via: "sync",
                        at: 0,
                        set_id: None,
                        label: None,
                    },
                    None,
                )
                .unwrap();
            mail.script(fault.unwrap());
            let _ = mail.move_mail(&message(1).envelope.at, ARCHIVE);
            if fault == Some(MoveFault::ServiceBefore) {
                mail.fail_find_after(0);
            }
            store.get_move(id).unwrap().unwrap()
        };
        let checked = ReconciledMail {
            first: Cell::new(true),
            mail: &mail,
            store: &store,
        };
        let notify = Alerts::default();
        let report = run_sync(
            stagecoach_sync::Services {
                mail: &checked,
                store: &store,
                judge: &judge,
                scorer: &DisabledScorer,
                notify: &notify,
            },
            &cfg(),
            false,
            &[],
        );
        assert_eq!(
            (report.executed, report.exit_code(), notify.0.borrow().len()),
            (executed, exit, alerts),
            "{name}: {report:?}"
        );
        assert_eq!(
            store.get_move(intent.id).unwrap().unwrap().state,
            state,
            "{name}"
        );
        if crash.is_some() {
            assert!(store.open_intents().unwrap().is_empty(), "{name}");
            assert_eq!(judge.calls.get(), 1, "{name}");
            assert!(mail
                .find(ARCHIVE, &message(1).envelope.key)
                .unwrap()
                .is_some());
        } else {
            assert_eq!((report.seen, judge.calls.get()), (0, 0), "{name}");
            assert_eq!(
                report.service_failure.is_some(),
                fault == Some(MoveFault::ServiceBefore),
                "{name}"
            );
        }
    }
}

#[test]
fn undo_crash_survives_database_reopen_and_sync_completes_link() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let mail = FakeMail::new([message(1)]);
    let judge = ScriptedJudge::new([(1, body(Kind::Reference, None))]);
    let original;
    {
        let store = SqliteStore::open(&path).unwrap();
        let report = run_sync(
            stagecoach_sync::Services {
                mail: &mail,
                store: &store,
                judge: &judge,
                scorer: &DisabledScorer,
                notify: &Alerts::default(),
            },
            &cfg(),
            false,
            &[],
        );
        assert_eq!(report.executed, 1);
        original = store
            .last_move(&message(1).envelope.key)
            .unwrap()
            .unwrap()
            .id;
        mail.script(MoveFault::CrashAfter);
        assert!(catch_unwind(AssertUnwindSafe(|| Mover::new(
            &mail,
            &store,
            Vec::<String>::new()
        )
        .undo(original, "cli")))
        .is_err());
    }
    let store = SqliteStore::open(&path).unwrap();
    let report = run_sync(
        stagecoach_sync::Services {
            mail: &mail,
            store: &store,
            judge: &judge,
            scorer: &DisabledScorer,
            notify: &Alerts::default(),
        },
        &cfg(),
        false,
        &[],
    );
    assert_eq!(report.plan[0].decision, Decision::HandsOff);
    assert_eq!((report.executed, report.exit_code()), (0, 0));
    let reverse = store
        .get_move(original)
        .unwrap()
        .unwrap()
        .undone_by
        .unwrap();
    assert_eq!(
        store.get_move(reverse).unwrap().unwrap().reverses,
        Some(original)
    );
    assert!(store.open_intents().unwrap().is_empty());
}

/// The mover preserves authorization and service errors and reports only a verified move as
/// executed: a changed location, a no-op, a copy, a loss and a refusal each leave the mail
/// unexecuted with no open intent, and a lost service leaves the intent for recovery.
#[test]
fn adapter_preserves_authorization_and_service_errors_and_reports_only_verified_execution() {
    enum Expected {
        Refused(ActError),
        Stale,
        Executed,
        Unexecuted,
        Service,
    }
    let key = message(1).envelope.key;
    let stale = || Location {
        folder: INBOX.into(),
        id: "stale".into(),
    };
    let at = || message(1).envelope.at;
    for (name, authorize, fault, expected) in [
        (
            "authorization service error",
            Err(ActError::Service("offline".into())),
            None,
            Expected::Refused(ActError::Service("offline".into())),
        ),
        (
            "authorization rejection",
            Err(ActError::Rejected("hands off".into())),
            None,
            Expected::Refused(ActError::Rejected("hands off".into())),
        ),
        ("stale location", Ok(stale()), None, Expected::Stale),
        ("verified move", Ok(at()), None, Expected::Executed),
        (
            "no-op",
            Ok(at()),
            Some(MoveFault::Noop),
            Expected::Unexecuted,
        ),
        (
            "copy",
            Ok(at()),
            Some(MoveFault::Copy),
            Expected::Unexecuted,
        ),
        (
            "loss",
            Ok(at()),
            Some(MoveFault::Lose),
            Expected::Unexecuted,
        ),
        (
            "refusal",
            Ok(at()),
            Some(MoveFault::Refuse),
            Expected::Unexecuted,
        ),
        (
            "service failed before the move",
            Ok(at()),
            Some(MoveFault::ServiceBefore),
            Expected::Service,
        ),
        (
            "service failed after the move",
            Ok(at()),
            Some(MoveFault::ServiceAfter),
            Expected::Service,
        ),
    ] {
        let mail = FakeMail::new([message(1)]);
        let store = SqliteStore::in_memory().unwrap();
        if let Some(fault) = fault {
            mail.script(fault);
        }
        let act = Mover::new(&mail, &store, Vec::<String>::new());
        let result = act
            .move_authorized::<ActError>(&key, INBOX, ARCHIVE, "sync", &mut || authorize.clone());
        match expected {
            Expected::Refused(error) => {
                assert_eq!(result.as_ref(), Err(&error), "{name}");
                assert!(store.recent_moves(10).unwrap().is_empty(), "{name}");
            }
            Expected::Service => {
                assert!(matches!(result, Err(ActError::Service(_))), "{name}");
                assert_eq!(store.open_intents().unwrap().len(), 1, "{name}");
            }
            expected => {
                assert_eq!(
                    result.unwrap().state == MoveState::Executed,
                    matches!(expected, Expected::Executed),
                    "{name}"
                );
                assert!(store.open_intents().unwrap().is_empty(), "{name}");
                if matches!(expected, Expected::Stale) {
                    assert!(mail.find(INBOX, &key).unwrap().is_some(), "{name}");
                }
            }
        }
    }
}

#[test]
fn authorization_and_verification_share_the_real_store_lock() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    use std::time::Duration;
    struct ProbeMail<'a> {
        mail: FakeMail,
        authorized: &'a AtomicBool,
        acquired: &'a AtomicBool,
    }
    impl MailBackend for ProbeMail<'_> {
        fn save_draft(
            &self,
            mail: &MailComposition,
        ) -> std::result::Result<SavedDraft, BackendError> {
            self.mail.save_draft(mail)
        }

        fn delete_draft(&self, draft: &SavedDraft) -> std::result::Result<(), BackendError> {
            self.mail.delete_draft(draft)
        }

        fn send(&self, mail: &MailComposition) -> std::result::Result<(), BackendError> {
            self.mail.send(mail)
        }

        fn search(
            &self,
            folder: &str,
            query: &str,
            limit: usize,
        ) -> std::result::Result<Vec<Envelope>, BackendError> {
            self.mail.search(folder, query, limit)
        }

        fn list(&self, folder: &str, n: usize) -> Result<Vec<Envelope>, BackendError> {
            self.mail.list(folder, n)
        }
        fn read(&self, at: &Location) -> Result<Message, BackendError> {
            self.mail.read(at)
        }
        fn find(&self, folder: &str, key: &MailKey) -> Result<Option<Location>, BackendError> {
            if self.authorized.load(Ordering::SeqCst) {
                assert!(
                    !self.acquired.load(Ordering::SeqCst),
                    "lock released before verification"
                );
            }
            self.mail.find(folder, key)
        }
        fn move_mail(&self, at: &Location, to: &str) -> Result<(), BackendError> {
            assert!(self.authorized.load(Ordering::SeqCst));
            assert!(
                !self.acquired.load(Ordering::SeqCst),
                "lock released before mutation"
            );
            self.mail.move_mail(at, to)
        }
        fn folders(&self) -> Result<Vec<String>, BackendError> {
            self.mail.folders()
        }
    }
    let store = SqliteStore::in_memory().unwrap();
    let authorized = AtomicBool::new(false);
    let acquired = AtomicBool::new(false);
    let mail = ProbeMail {
        mail: FakeMail::new([message(1)]),
        authorized: &authorized,
        acquired: &acquired,
    };
    let act = Mover::new(&mail, &store, Vec::<String>::new());
    std::thread::scope(|scope| {
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let mut worker = None;
        assert!(
            act.move_authorized::<ActError>(
                &message(1).envelope.key,
                INBOX,
                ARCHIVE,
                "sync",
                &mut || {
                    authorized.store(true, Ordering::SeqCst);
                    let (store, acquired, started_tx, done_tx) =
                        (&store, &acquired, started_tx.clone(), done_tx.clone());
                    worker = Some(scope.spawn(move || {
                        started_tx.send(()).unwrap();
                        let _guard = store.lock().unwrap();
                        acquired.store(true, Ordering::SeqCst);
                        done_tx.send(()).unwrap();
                    }));
                    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                    assert!(
                        done_rx.recv_timeout(Duration::from_millis(40)).is_err(),
                        "authorization ran without lock"
                    );
                    Ok(message(1).envelope.at)
                }
            )
            .unwrap()
            .state
                == MoveState::Executed
        );
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.unwrap().join().unwrap();
    });
    assert_eq!(
        store
            .last_move(&message(1).envelope.key)
            .unwrap()
            .unwrap()
            .state,
        MoveState::Executed
    );
}

/// The undo handlers share one outcome vocabulary: an executed, rejected or unverified reversal
/// maps to its exit code, status shows the same move, and the human text names the state.
#[test]
fn command_handlers_use_shared_fakes_for_undo_outcomes() {
    for fault in [None, Some(MoveFault::Noop), Some(MoveFault::Copy)] {
        let mail = FakeMail::new([message(1)]);
        let store = SqliteStore::in_memory().unwrap();
        let original = Mover::new(&mail, &store, Vec::<String>::new())
            .move_mail(&message(1).envelope.key, INBOX, ARCHIVE, "test")
            .unwrap()
            .move_id
            .unwrap();
        if let Some(fault) = fault {
            mail.script(fault);
        }
        let (value, code) = stagecoach_cli::undo::execute(&mail, &store, &[], original).unwrap();
        assert_eq!(code, i32::from(fault.is_some()));
        assert_eq!(
            value["state"],
            match fault {
                None => "executed",
                Some(MoveFault::Noop) => "rejected",
                _ => "unverified",
            }
        );
        let moves = stagecoach_cli::output::status(&store).unwrap();
        assert_eq!(moves["recent_moves"][0]["id"], value["move_id"]);
        assert!(stagecoach_cli::output::human("undo", &value)
            .contains(value["state"].as_str().unwrap()));
        assert!(
            stagecoach_cli::output::status(&store).unwrap()["open_intents"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn real_judge_and_sync_share_attachment_protection_with_shared_fakes() {
    use std::{fs, os::unix::fs::PermissionsExt};
    for (content_type, text, protect) in [
        ("image/png", None, true),
        ("application/pdf", None, true),
        ("application/pdf", Some("readable receipt"), false),
    ] {
        let server = crate::common::Server::new(vec![crate::common::completion(None)]);
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("dummy.key");
        let policy = dir.path().join("policy.md");
        fs::write(&key, "dummy-token").unwrap();
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&policy, "Classify synthetic evidence.").unwrap();
        let judge = stagecoach_judge::LlmJudge::new(stagecoach_judge::JudgeConfig {
            base_url: server.url.clone(),
            model: "fixture".into(),
            key_file: key,
            policy_file: policy,
            folders: vec![],
            reasoning_effort: None,
            timeout_secs: 2,
            body_chars: 8000,
            owner_addresses: vec![],
        })
        .unwrap();
        let mut m = message(1);
        m.attachments = vec![Attachment {
            filename: "evidence".into(),
            content_type: content_type.into(),
            text: text.map(String::from),
        }];
        m.envelope.has_attachment = true;
        let mail = FakeMail::new([m]);
        let store = SqliteStore::in_memory().unwrap();
        let alerts = Alerts::default();
        let report = run_sync(
            stagecoach_sync::Services {
                mail: &mail,
                store: &store,
                judge: &judge,
                scorer: &DisabledScorer,
                notify: &alerts,
            },
            &cfg(),
            false,
            &[],
        );
        assert_eq!(report.exit_code(), 0);
        assert_eq!(report.executed, usize::from(!protect));
        let cached = store.verdict(&message(1).envelope.key).unwrap().unwrap();
        assert!(
            matches!(cached.body, VerdictBody::Judged { attachment_unread, .. } if attachment_unread == protect)
        );
        if protect {
            assert_eq!(
                report.plan[0].decision,
                Decision::Stay {
                    reason: StayReason::AttachmentUnread
                }
            );
        }
        server.finish();
    }
}

struct CountedMail {
    inner: FakeMail,
    calls: RefCell<Vec<(String, std::time::Duration)>>,
    flag_on_refresh: bool,
}
impl CountedMail {
    fn record<T>(&self, name: String, operation: impl FnOnce() -> T) -> T {
        let start = std::time::Instant::now();
        let result = operation();
        self.calls.borrow_mut().push((name, start.elapsed()));
        result
    }
}
impl MailBackend for CountedMail {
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

    fn list(&self, folder: &str, limit: usize) -> Result<Vec<Envelope>, BackendError> {
        if self.flag_on_refresh && self.calls.borrow().iter().any(|(s, _)| s == "list:Inbox") {
            let mut changed = message(1);
            changed.envelope.flagged = true;
            self.inner.insert(changed);
        }
        self.record(format!("list:{folder}"), || self.inner.list(folder, limit))
    }
    fn read(&self, at: &Location) -> Result<Message, BackendError> {
        self.record(format!("read:{}", at.id), || self.inner.read(at))
    }
    fn find(&self, folder: &str, key: &MailKey) -> Result<Option<Location>, BackendError> {
        self.record(format!("find:{folder}:{}", key.0), || {
            self.inner.find(folder, key)
        })
    }
    fn move_mail(&self, at: &Location, to: &str) -> Result<(), BackendError> {
        self.record(format!("move:{}", at.id), || self.inner.move_mail(at, to))
    }
    fn folders(&self) -> Result<Vec<String>, BackendError> {
        panic!("unexpected folder query")
    }
}
struct LowScorer;
impl Scorer for LowScorer {
    fn score(&self, _: &Message) -> Score {
        Score::Ok(0.1)
    }
}

/// A writable sync reads each mail it judges exactly once, lists before and after the batch,
/// never moves more than the batch — and never moves at all when the destination already holds
/// the mail or a refresh shows it flagged.
#[test]
fn writable_sync_budgets_backend_calls_and_never_moves_into_duplicates_or_flagged_mail() {
    #[derive(Debug, PartialEq)]
    enum Guard {
        None,
        Duplicate,
        Flagged,
    }
    for (n, k, guard) in [
        (1, 1, Guard::None),
        (100, 0, Guard::None),
        (100, 12, Guard::None),
        (1, 1, Guard::Duplicate),
        (1, 1, Guard::Flagged),
    ] {
        let mail = CountedMail {
            inner: FakeMail::new((1..=n).map(message)),
            calls: RefCell::new(vec![]),
            flag_on_refresh: guard == Guard::Flagged,
        };
        if guard == Guard::Duplicate {
            let mut copy = message(1);
            copy.envelope.at.folder = ARCHIVE.into();
            mail.inner.insert(copy);
        }
        let store = SqliteStore::in_memory().unwrap();
        let judge = ScriptedJudge::new((1..=n).map(|id| (id, body(Kind::Reference, None))));
        let mut config = cfg();
        config.batch_cap = k;
        config.scorer_enabled = true;
        let report = run_sync(
            stagecoach_sync::Services {
                mail: &mail,
                store: &store,
                judge: &judge,
                scorer: &LowScorer,
                notify: &Alerts::default(),
            },
            &config,
            false,
            &[],
        );
        assert_eq!(
            report.exit_code(),
            i32::from(guard != Guard::None),
            "{guard:?}: {:?}",
            report.errors
        );
        let calls = mail.calls.borrow();
        let names: Vec<_> = calls.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(report.timings.read.count, k, "{guard:?}");
        assert_eq!(
            names.iter().filter(|s| s.starts_with("read:")).count(),
            k,
            "{guard:?}"
        );
        assert!(store.open_intents().unwrap().is_empty(), "{guard:?}");
        if guard != Guard::None {
            assert_eq!(
                (
                    report.judged,
                    report.planned_moves,
                    report.executed,
                    report.failed
                ),
                (1, 1, 0, 1),
                "{guard:?}"
            );
            assert!(!names.iter().any(|s| s.starts_with("move:")), "{guard:?}");
            assert!(mail
                .inner
                .find(INBOX, &message(1).envelope.key)
                .unwrap()
                .is_some());
            continue;
        }
        assert_eq!((report.seen, report.judged, report.executed), (n, k, k));
        assert_eq!(names[0], "list:Inbox");
        assert!(names[1..1 + k].iter().all(|s| s.starts_with("read:")));
        if k > 0 {
            assert_eq!(&names[k + 1..k + 3], ["list:Inbox", "list:Archive"]);
            assert!(names[k + 3..2 * k + 3]
                .iter()
                .all(|s| s.starts_with("move:")));
            assert_eq!(&names[2 * k + 3..], ["list:Inbox", "list:Archive"]);
        } else {
            assert_eq!(names.len(), 1);
        }
        let recorded = store.recent_moves(k).unwrap();
        assert_eq!(recorded.len(), k, "exactly the batch is recorded");
        assert!(recorded.iter().all(|m| m.state == MoveState::Executed));
        eprintln!(
            "Writable N={n} K={k}: {} backend calls in {:?}",
            names.len(),
            calls
                .iter()
                .map(|(_, elapsed)| *elapsed)
                .sum::<std::time::Duration>()
        );
    }
}

/// A sync publishes one durable set per batch, whatever its destinations, that survives a
/// reopen, is listed in words, and is undone through MCP with every mail read back in the
/// Inbox; a replay writes nothing, and the next sync leaves the undone mails alone.
#[test]
fn automatic_set_survives_reopen_and_mcp_undo_restores_every_mail_and_the_next_run_hands_off() {
    use stagecoach_mcp::{
        core::{Core, Ctx},
        registry::{ActInput, ChangesInput, ReadInput},
    };
    for (name, destinations, actions, label) in [
        ("same destination", vec![None, None], 0, "2 mails archived"),
        (
            "mixed destinations",
            vec![None, Some("Finance")],
            1,
            "2 mails moved: 1 archived, 1 to Finance",
        ),
    ] {
        let n = destinations.len() + actions;
        let planned = destinations.len();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("automatic.db");
        let mail = FakeMail::new((1..=n).map(message));
        let store = SqliteStore::open(&path).unwrap();
        let judge = ScriptedJudge::new(
            destinations
                .iter()
                .enumerate()
                .map(|(i, folder)| (i + 1, body(Kind::Reference, *folder)))
                .chain((destinations.len() + 1..=n).map(|i| (i, body(Kind::UserAction, None)))),
        );
        let notify = Alerts::default();
        let folders = vec!["Finance".into()];
        let report = run_sync(
            stagecoach_sync::Services {
                mail: &mail,
                store: &store,
                judge: &judge,
                scorer: &DisabledScorer,
                notify: &notify,
            },
            &cfg(),
            false,
            &folders,
        );
        assert_eq!(
            (
                report.judged,
                report.planned_moves,
                report.executed,
                report.exit_code()
            ),
            (n, planned, planned, 0),
            "{name}"
        );
        assert!(notify.0.borrow().is_empty(), "{name}");
        for (id, destination) in destinations.iter().enumerate() {
            assert!(
                mail.find(
                    destination.unwrap_or(ARCHIVE),
                    &message(id + 1).envelope.key
                )
                .unwrap()
                .is_some(),
                "{name}"
            );
        }
        drop(store);
        let store = SqliteStore::open(&path).unwrap();
        let moves: Vec<_> = store
            .changes(None, "owner")
            .unwrap()
            .into_iter()
            .map(|row| match row {
                ChangeRecord::Move(row) => row,
                _ => panic!("unexpected change"),
            })
            .collect();
        let set = moves[0].set_id.clone().unwrap();
        assert!(moves
            .iter()
            .all(|row| row.state == MoveState::Executed && row.set_id.as_deref() == Some(&set)));
        assert!(moves[0]
            .label
            .as_deref()
            .unwrap()
            .starts_with("Automatic sorting, "));
        assert_eq!(store.changes(Some(&set), "owner").unwrap().len(), planned);
        let core = Core::new(mail.clone(), store, folders.clone());
        let ctx = Ctx::new("owner");
        let listing = core.changes(ChangesInput::default(), &ctx).unwrap();
        // The recent list says what the set is in words, with the time of its last item.
        // These automatic moves carry no per-mail label, so the mails are counted per outcome.
        assert_eq!(listing["sets"][0]["set_id"], serde_json::json!(set));
        assert_eq!(
            listing["sets"][0]["label"],
            serde_json::json!(label),
            "{name}"
        );
        assert!(listing["sets"][0]["at"].as_i64().is_some());
        core.act(
            ActInput::Undo {
                set_id: set.clone(),
            },
            &ctx,
        )
        .unwrap();
        for id in 1..=n {
            core.read(ReadInput {
                key: message(id).envelope.key.0,
                folder: INBOX.into(),
                part: None,
            })
            .unwrap();
        }
        // Replaying an undo creates no further move records.
        core.act(ActInput::Undo { set_id: set }, &Ctx::new("owner"))
            .unwrap();
        let store = SqliteStore::open(&path).unwrap();
        let records = store.recent_moves(10).unwrap();
        assert_eq!(records.len(), 2 * planned, "{name}");
        assert_eq!(
            records.iter().filter(|r| r.undone_by.is_some()).count(),
            planned,
            "{name}"
        );
        assert!(records.iter().all(|r| r.set_id.is_some()), "{name}");
        for original in moves {
            let reverse = store
                .get_move(original.id)
                .unwrap()
                .unwrap()
                .undone_by
                .unwrap();
            assert_eq!(
                store.get_move(reverse).unwrap().unwrap().reverses,
                Some(original.id),
                "{name}"
            );
        }
        let report = run_sync(
            stagecoach_sync::Services {
                mail: &mail,
                store: &store,
                judge: &judge,
                scorer: &DisabledScorer,
                notify: &notify,
            },
            &cfg(),
            false,
            &folders,
        );
        assert_eq!(
            (report.judged, report.executed, report.exit_code()),
            (0, 0, 0),
            "{name}"
        );
        for id in 1..=planned {
            let key = message(id).envelope.key;
            assert_eq!(
                report.plan.iter().find(|p| p.key == key).unwrap().decision,
                Decision::HandsOff,
                "{name}"
            );
        }
        assert!(notify.0.borrow().is_empty(), "{name}");
    }
}

#[test]
fn automatic_sets_are_bounded_and_remaining_moves_get_a_new_set() {
    let mail = FakeMail::new((1..=21).map(message));
    let store = SqliteStore::in_memory().unwrap();
    let judge = ScriptedJudge::new((1..=21).map(|id| (id, body(Kind::Reference, None))));
    let notify = Alerts::default();
    let cfg = cfg();
    let run = || {
        run_sync(
            stagecoach_sync::Services {
                mail: &mail,
                store: &store,
                judge: &judge,
                scorer: &DisabledScorer,
                notify: &notify,
            },
            &cfg,
            false,
            &[],
        )
    };
    let first = run();
    assert_eq!(
        (
            first.planned_moves,
            first.executed,
            first.deferred_moves,
            first.exit_code()
        ),
        (21, 21, 0, 0)
    );
    let first_set = store.recent_moves(1).unwrap()[0].set_id.clone().unwrap();
    assert_eq!(store.changes(Some(&first_set), "owner").unwrap().len(), 21);
    assert_eq!(run().executed, 0);
    assert_eq!(store.changes(None, "owner").unwrap().len(), 21);
    let core = stagecoach_mcp::core::Core::new(mail, store, vec![]);
    let ctx = stagecoach_mcp::core::Ctx::new("owner");
    let result = core
        .act(
            stagecoach_mcp::registry::ActInput::Undo { set_id: first_set },
            &ctx,
        )
        .unwrap();
    assert_eq!(result["incomplete"], false);
    for id in 1..=21 {
        core.read(stagecoach_mcp::registry::ReadInput {
            key: message(id).envelope.key.0,
            folder: INBOX.into(),
            part: None,
        })
        .unwrap();
    }
}

#[test]
fn empty_staying_and_dry_runs_create_no_sets() {
    for (count, kind, dry) in [
        (0, Kind::Reference, false),
        (2, Kind::UserAction, false),
        (2, Kind::Reference, true),
    ] {
        let mail = FakeMail::new((1..=count).map(message));
        let store = SqliteStore::in_memory().unwrap();
        let judge = ScriptedJudge::new((1..=count).map(|id| (id, body(kind, None))));
        let report = run_sync(
            stagecoach_sync::Services {
                mail: &mail,
                store: &store,
                judge: &judge,
                scorer: &DisabledScorer,
                notify: &Alerts::default(),
            },
            &cfg(),
            dry,
            &[],
        );
        assert_eq!((report.executed, report.exit_code()), (0, 0));
        assert!(store.changes(None, "owner").unwrap().is_empty());
    }
}

/// A set undo walks dependent moves newest-first through the same receipt as MCP: when the
/// second reversal fails the first is not even attempted, and a retry completes both in order.
#[test]
fn cli_set_undo_walks_dependent_moves_newest_first_and_retries_partial_failure() {
    use stagecoach_cli::undo::execute_set;
    let mail = FakeMail::new([message(1)]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let store = SqliteStore::open(&path).unwrap();
    let core = stagecoach_mcp::core::Core::new(
        mail.clone(),
        SqliteStore::open(&path).unwrap(),
        vec!["Finance".into()],
    );
    let mover = Mover::new(&mail, &store, ["Finance"]).with_set(Some("chain"), None);
    let first = mover
        .move_mail(&message(1).envelope.key, INBOX, ARCHIVE, "sync")
        .unwrap()
        .move_id
        .unwrap();
    let second = mover
        .move_mail(&message(1).envelope.key, ARCHIVE, "Finance", "sync")
        .unwrap()
        .move_id
        .unwrap();
    mail.script(MoveFault::Noop);
    let (failed, code) = execute_set(&core, "chain").unwrap();
    assert_eq!(code, 1);
    assert_eq!(failed["changes"].as_array().unwrap().len(), 1);
    assert!(store.get_move(first).unwrap().unwrap().undone_by.is_none());
    let (done, code) = execute_set(&core, "chain").unwrap();
    assert_eq!(code, 0);
    assert_eq!(done["changes"].as_array().unwrap().len(), 2);
    assert!(mail
        .find(INBOX, &message(1).envelope.key)
        .unwrap()
        .is_some());
    let reversals = store.changes(done["set_id"].as_str(), "cli").unwrap();
    let ChangeRecord::Move(last) = &reversals[0] else {
        panic!("move expected")
    };
    assert_eq!(last.reverses, Some(first));
    let ChangeRecord::Move(previous) = &reversals[1] else {
        panic!("move expected")
    };
    assert_eq!(previous.reverses, Some(second));
}

#[test]
fn sync_publishes_only_new_matter_inputs_and_keeps_dry_runs_read_only() {
    let mail = FakeMail::new([message(1), message(2)]);
    let judge = ScriptedJudge::new([
        (1, body(Kind::UserAction, None)),
        (2, body(Kind::Reference, None)),
    ]);
    let store = SqliteStore::in_memory().unwrap();
    let cfg = Config {
        matters_enabled: true,
        preview_owner_addresses: Some(Vec::new()),
        ..cfg()
    };
    let run = |dry| {
        run_sync(
            stagecoach_sync::Services {
                mail: &mail,
                store: &store,
                judge: &judge,
                scorer: &DisabledScorer,
                notify: &Alerts::default(),
            },
            &cfg,
            dry,
            &[],
        )
    };
    let backend = matter_calendar();
    let apply = |dry, report: &mut stagecoach_sync::run::Report| {
        stagecoach_sync::matters::apply(
            &backend,
            &store,
            &mail,
            stagecoach_sync::matters::Config {
                event_calendar: None,
                lists: Some(stagecoach_matters::live::ListScope {
                    action: "Tasks",
                    waiting: "Waiting",
                    groups: &Default::default(),
                }),
                zone: "Australia/Sydney",
                owners: &[],
                mem: &Default::default(),
            },
            dry,
            report,
        )
        .unwrap()
    };
    let mut dry = run(true);
    assert_eq!(dry.preview_mails.len(), 2);
    assert_eq!(dry.preview_quotes_owner.len(), 2);
    assert!(dry
        .preview_mails
        .iter()
        .all(|(m, _)| m.body_text.is_empty() && m.attachments.is_empty()));
    apply(true, &mut dry);
    assert_eq!(dry.matter_plan.len(), 2);
    assert!(backend.events.borrow().is_empty());
    assert!(store.matter_inputs().unwrap().is_empty());
    assert!(store.verdict(&message(1).envelope.key).unwrap().is_none());
    backend.todo_reads.borrow_mut().clear();
    let mut live = run(false);
    assert_eq!(live.judged, 2);
    let pending = store.matter_inputs().unwrap();
    assert_eq!(pending.len(), 2);
    for (m, v) in pending {
        assert_eq!(m.envelope.key, v.key);
        assert_eq!(store.verdict(&v.key).unwrap().as_ref(), Some(&v));
    }
    apply(false, &mut live);
    assert_eq!(&*backend.todo_reads.borrow(), &["Tasks", "Waiting"]);
    assert_eq!(backend.events.borrow().len(), 1);
    assert_eq!(store.matters().unwrap().len(), 1);
    backend.todo_reads.borrow_mut().clear();
    let mut again = run(false);
    apply(false, &mut again);
    assert_eq!(&*backend.todo_reads.borrow(), &["Tasks", "Waiting"]);
    assert_eq!(again.judged, 0);
    assert!(store.matter_inputs().unwrap().is_empty());
    let output = stagecoach_cli::output::sync_verbose(&live, false);
    assert_eq!(output["mail_set_id"], serde_json::json!(live.mail_set));
    assert_ne!(output["mail_set_id"], output["set_id"]);
    let rows = store.changes(live.matter_set.as_deref(), "cli").unwrap();
    assert!(rows.iter().all(|r| matches!(r, ChangeRecord::Calendar(_))));
    assert!(store
        .recent_moves(20)
        .unwrap()
        .iter()
        .any(|m| m.set_id != live.matter_set));
}

/// Inputs published under one set keep it across connections; a full set hands the rest to a
/// new set, and a closed set refuses further publication.
#[test]
fn published_inputs_keep_their_set_across_connections_and_handoff_when_full() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let publisher = SqliteStore::open(&path).unwrap();
    let consumer = SqliteStore::open(&path).unwrap();
    let cal = stagecoach_calendula::testing::FakeCalendar::new(
        ["Tasks", "Waiting"]
            .map(|id| calendar::Calendar {
                id: id.into(),
                name: id.into(),
                components: None,
                timezone: None,
            })
            .to_vec(),
        vec![],
    );
    let mail = FakeMail::new([]);
    for id in 0..11 {
        let m = message(id);
        let v = Verdict {
            key: m.envelope.key.clone(),
            body: body(Kind::UserAction, None),
            model: "test".into(),
            policy: "test".into(),
            at: 0,
            score: None,
        };
        publisher.publish_matter_mail(&m, &v).unwrap();
    }
    drop(publisher);
    let apply = |set: &str| {
        let mut r = stagecoach_sync::run::Report {
            matter_set: Some(set.into()),
            ..Default::default()
        };
        stagecoach_sync::matters::apply(
            &cal,
            &consumer,
            &mail,
            stagecoach_sync::matters::Config {
                event_calendar: None,
                lists: Some(stagecoach_matters::live::ListScope {
                    action: "Tasks",
                    waiting: "Waiting",
                    groups: &Default::default(),
                }),
                zone: "UTC",
                owners: &[],
                mem: &Default::default(),
            },
            false,
            &mut r,
        )
        .unwrap();
    };
    apply("B");
    assert_eq!(consumer.changes(Some("B"), "cli").unwrap().len(), 22);
    assert!(consumer.matter_inputs().unwrap().is_empty());
    assert_eq!(consumer.matters().unwrap().len(), 11);
    let old = message(12);
    let verdict = Verdict {
        key: old.envelope.key.clone(),
        body: body(Kind::UserAction, None),
        model: "fixture".into(),
        policy: "test".into(),
        at: 0,
        score: None,
    };
    consumer.close_set("local-legacy-mail", "cli", 1).unwrap();
    consumer.publish_matter_mail(&old, &verdict).unwrap();
    apply("current-matter");
    assert_eq!(
        consumer
            .changes(Some("current-matter"), "cli")
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn sent_failure_reports_the_verified_matter_and_undo_set() {
    let s = SqliteStore::in_memory().unwrap();
    let m = message(1);
    let v = Verdict {
        key: m.envelope.key.clone(),
        body: body(Kind::UserAction, None),
        model: "test".into(),
        policy: "test".into(),
        at: 0,
        score: None,
    };
    s.publish_matter_mail(&m, &v).unwrap();
    let cal = stagecoach_calendula::testing::FakeCalendar::new(
        ["Tasks", "Waiting"]
            .map(|id| calendar::Calendar {
                id: id.into(),
                name: id.into(),
                components: None,
                timezone: None,
            })
            .to_vec(),
        vec![],
    );
    let mail = FakeMail::new([]);
    mail.fail_list("Sent");
    let mut r = stagecoach_sync::run::Report {
        matter_set: Some("A".into()),
        ..Default::default()
    };
    assert!(stagecoach_sync::matters::apply(
        &cal,
        &s,
        &mail,
        stagecoach_sync::matters::Config {
            event_calendar: None,
            lists: Some(stagecoach_matters::live::ListScope {
                action: "Tasks",
                waiting: "Waiting",
                groups: &Default::default()
            }),
            zone: "UTC",
            owners: &[],
            mem: &Default::default()
        },
        false,
        &mut r
    )
    .is_err());
    let output = stagecoach_cli::output::sync_verbose(&r, false);
    assert_eq!(output["set_id"], "A");
    assert!(output["matters"][0].as_str().unwrap().contains("create"));
    assert_eq!(s.changes(Some("A"), "cli").unwrap().len(), 2);
}

#[test]
fn matter_preview_has_a_separate_budget_and_replaces_old_pending_judgments() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state");
    let s = SqliteStore::open(&db).unwrap();
    let m = message(1);
    let v = Verdict {
        key: m.envelope.key.clone(),
        body: body(Kind::UserAction, None),
        model: "test".into(),
        policy: "test".into(),
        at: 0,
        score: None,
    };
    let mut old = v.clone();
    old.body = body(Kind::Waiting, None);
    s.publish_matter_mail(&m, &old).unwrap();
    drop(s);
    let s = SqliteStore::open(&db).unwrap();
    let cal = stagecoach_calendula::testing::FakeCalendar::new(
        ["Tasks", "Waiting"]
            .map(|id| calendar::Calendar {
                id: id.into(),
                name: id.into(),
                components: None,
                timezone: None,
            })
            .to_vec(),
        vec![],
    );
    let mail = FakeMail::new([]);
    let mut r = stagecoach_sync::run::Report {
        matter_set: Some("dry".into()),
        planned_moves: 19,
        preview_mails: vec![(m.clone(), v.clone())],
        ..Default::default()
    };
    let apply = |dry: bool, r: &mut stagecoach_sync::run::Report| {
        stagecoach_sync::matters::apply(
            &cal,
            &s,
            &mail,
            stagecoach_sync::matters::Config {
                event_calendar: None,
                lists: Some(stagecoach_matters::live::ListScope {
                    action: "Tasks",
                    waiting: "Waiting",
                    groups: &Default::default(),
                }),
                zone: "UTC",
                owners: &[],
                mem: &Default::default(),
            },
            dry,
            r,
        )
        .unwrap()
    };
    apply(true, &mut r);
    let preview = r.matter_plan;
    assert_eq!(preview.len(), 1);
    assert!(preview[0].contains("create") && preview[0].contains("Tasks"));
    for i in 0..19 {
        let id = s
            .begin_move(
                stagecoach_types::MoveIntent {
                    key: &MailKey(format!("m{i}")),
                    from: INBOX,
                    to: ARCHIVE,
                    via: "sync",
                    at: 0,
                    set_id: Some("automatic-mail"),
                    label: None,
                },
                None,
            )
            .unwrap();
        s.finish_move(id, MoveState::Executed).unwrap();
    }
    s.publish_matter_mail(&m, &v).unwrap();
    let mut r = stagecoach_sync::run::Report {
        matter_set: Some("live".into()),
        ..Default::default()
    };
    apply(false, &mut r);
    assert_eq!(r.matter_plan, preview);
    let record = s.matters().unwrap().pop().unwrap();
    assert_eq!(record.calendar, "Tasks");
    assert_eq!(record.cache.mails[0].key, m.envelope.key.0);
    assert_eq!(s.changes(Some("live"), "cli").unwrap().len(), 2);
    assert!(s.changes(Some("old-policy"), "cli").unwrap().is_empty());
}

#[test]
fn repaired_himalaya_read_retries_the_same_sent_page() {
    use stagecoach_himalaya::{CommandOutput, CommandRunner, Config, Himalaya};
    use std::{cell::Cell, path::Path, time::Duration};
    struct Runner<'a>(&'a Cell<u8>);
    impl CommandRunner for Runner<'_> {
        fn run(
            &self,
            _: &Path,
            argv: &[String],
            _: Duration,
        ) -> Result<CommandOutput, BackendError> {
            assert!(argv.iter().any(|v| v == "--mailbox=Sent"));
            let value = if argv.iter().any(|v| v == "list") {
                assert!(argv
                    .windows(2)
                    .any(|pair| pair == ["--page-size", "60"] || pair == ["--page-size", "5000"]));
                let mut page: serde_json::Value = serde_json::from_str(include_str!(
                    "../../himalaya/tests/fixtures/envelopes.json"
                ))
                .unwrap();
                page["envelopes"][0] = serde_json::Value::Null;
                page["envelopes"][1]["date"] = serde_json::json!("2026-11-16T09:00:00Z");
                page
            } else if self.0.get() == 2 {
                return Err(BackendError::Other("process refused command line".into()));
            } else if self.0.get() == 1 {
                serde_json::json!({"error":"invalid command","code":"usage-invalid","sources":[],"backtrace":null})
            } else {
                let mut msg: serde_json::Value = serde_json::from_str(include_str!(
                    "../../himalaya/tests/fixtures/message.json"
                ))
                .unwrap();
                msg["headers"]["inReplyTo"] = serde_json::json!(["mail-1@example.test"]);
                msg
            };
            Ok(CommandOutput {
                exit_code: Some(0),
                stdout: serde_json::to_vec(&value).unwrap(),
                stderr: vec![],
            })
        }
    }
    let store = SqliteStore::in_memory().unwrap();
    let broken = Cell::new(2);
    let adapter = Himalaya::with_runner(Config::default(), Runner(&broken));
    assert!(adapter.list("Sent", usize::MAX).is_err());
    let backend = matter_calendar();
    publish_action(&store, 1);
    let apply = || {
        let mut report = stagecoach_sync::run::Report {
            matter_set: Some("run".into()),
            ..Default::default()
        };
        stagecoach_sync::matters::apply(
            &backend,
            &store,
            &adapter,
            stagecoach_sync::matters::Config {
                event_calendar: None,
                lists: Some(stagecoach_matters::live::ListScope {
                    action: "Tasks",
                    waiting: "Waiting",
                    groups: &Default::default(),
                }),
                zone: "UTC",
                owners: &[],
                mem: &Default::default(),
            },
            false,
            &mut report,
        )?;
        Ok::<_, String>(report)
    };
    assert!(apply().is_err());
    assert_eq!(store.matters().unwrap()[0].matter.mails.len(), 1);
    broken.set(1);
    assert!(apply().is_err());
    broken.set(0);
    let report = apply().unwrap();
    assert!(report
        .matter_plan
        .iter()
        .any(|p| p.contains("1 unreadable Sent")));
    let r = store.matters().unwrap().pop().unwrap();
    assert!(r.question.is_some());
    assert_eq!(r.matter.mails[1].key.0, "garden-1@example.org");
}

fn matter_calendar() -> stagecoach_calendula::testing::FakeCalendar {
    stagecoach_calendula::testing::FakeCalendar::new(
        ["Tasks", "Waiting"]
            .map(|name| calendar::Calendar {
                id: name.into(),
                name: name.into(),
                components: None,
                timezone: None,
            })
            .to_vec(),
        vec![],
    )
}

fn publish_action(store: &dyn Store, id: usize) {
    let m = message(id);
    let v = Verdict {
        key: m.envelope.key.clone(),
        body: body(Kind::UserAction, None),
        at: 0,
        score: None,
        policy: "test".into(),
        model: "test".into(),
    };
    store.publish_matter_mail(&m, &v).unwrap();
}

#[test]
fn lost_calendar_response_and_revision_refusal_fail_sync() {
    for lost in [false, true] {
        let store = SqliteStore::in_memory().unwrap();
        for id in [1, 2] {
            publish_action(&store, id);
        }
        let backend = matter_calendar();
        backend.next_mutation.replace(Some(if lost {
            Ok(calendar::CalendarMutation::Unconfirmed { object_id: None })
        } else {
            Err(calendar::CalendarError::Conflict("revision refused".into()))
        }));
        let mut report = stagecoach_sync::run::Report {
            matter_set: Some("next".into()),
            ..Default::default()
        };
        stagecoach_sync::matters::apply(
            &backend,
            &store,
            &FakeMail::default(),
            stagecoach_sync::matters::Config {
                event_calendar: None,
                lists: Some(stagecoach_matters::live::ListScope {
                    action: "Tasks",
                    waiting: "Waiting",
                    groups: &Default::default(),
                }),
                zone: "UTC",
                owners: &[],
                mem: &Default::default(),
            },
            false,
            &mut report,
        )
        .unwrap();
        assert_eq!(report.exit_code(), 1);
        let pending = store.matter_inputs().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0.envelope.key, message(1).envelope.key);
        let record = &store.matters().unwrap()[0];
        assert_eq!(record.matter.mails[0].key, message(2).envelope.key);
        let receipt = &store.calendar_changes().unwrap()[0];
        if lost {
            assert!(
                report.errors[0].contains("next")
                    && report.errors[0].contains("stagecoach-matter-mail-1@example.test")
            );
            assert!(matches!(
                receipt.mutation,
                Some(calendar::CalendarMutation::Unconfirmed { .. })
            ));
            let mut retry = stagecoach_sync::run::Report {
                matter_set: Some("retry".into()),
                ..Default::default()
            };
            stagecoach_sync::matters::apply(
                &backend,
                &store,
                &FakeMail::default(),
                stagecoach_sync::matters::Config {
                    event_calendar: None,
                    lists: Some(stagecoach_matters::live::ListScope {
                        action: "Tasks",
                        waiting: "Waiting",
                        groups: &Default::default(),
                    }),
                    zone: "UTC",
                    owners: &[],
                    mem: &Default::default(),
                },
                false,
                &mut retry,
            )
            .unwrap();
            assert_eq!(retry.exit_code(), 1);
            assert_eq!(retry.errors, report.errors);
            assert_eq!(store.calendar_changes().unwrap().len(), 3);
        } else {
            assert!(receipt.rejected);
        }
    }
}

#[test]
fn unjudgeable_replaces_pending_waiting_in_preview_and_live() {
    let m = message(1);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state");
    let store = SqliteStore::open(&db).unwrap();
    let mail = FakeMail::new([m.clone()]);
    let mut cfg = Config {
        matters_enabled: true,
        ..cfg()
    };
    let alerts = Alerts::default();
    let judge = ScriptedJudge::new([(1, body(Kind::Waiting, None))]);
    run_sync(
        stagecoach_sync::Services {
            mail: &mail,
            store: &store,
            judge: &judge,
            scorer: &DisabledScorer,
            notify: &alerts,
        },
        &cfg,
        false,
        &[],
    );
    let (_, mut old) = store.matter_inputs().unwrap().pop().unwrap();
    old.policy = "earlier-policy".into();
    store.publish_matter_mail(&m, &old).unwrap();
    cfg.rejudge = true;
    let judge = ScriptedJudge::new([(
        1,
        VerdictBody::Unjudgeable {
            error: "bad judgment".into(),
            fail_count: 1,
            retry_after: 0,
        },
    )]);
    let cal = matter_calendar();
    for dry in [true, false] {
        let mut report = run_sync(
            stagecoach_sync::Services {
                mail: &mail,
                store: &store,
                judge: &judge,
                scorer: &DisabledScorer,
                notify: &alerts,
            },
            &cfg,
            dry,
            &[],
        );
        assert_eq!(report.unjudgeable, 1);
        assert_eq!(store.matter_inputs().unwrap().len(), usize::from(dry));
        stagecoach_sync::matters::apply(
            &cal,
            &store,
            &mail,
            stagecoach_sync::matters::Config {
                event_calendar: None,
                lists: Some(stagecoach_matters::live::ListScope {
                    action: "Tasks",
                    waiting: "Waiting",
                    groups: &Default::default(),
                }),
                zone: "UTC",
                owners: &[],
                mem: &Default::default(),
            },
            dry,
            &mut report,
        )
        .unwrap();
        assert!(report.matter_plan.is_empty());
        assert!(cal.events.borrow().is_empty());
    }
    assert!(matches!(
        store.verdict(&m.envelope.key).unwrap().unwrap().body,
        VerdictBody::Unjudgeable { .. }
    ));
}

#[test]
fn missing_create_readback_warns_until_next_census_claims_it() {
    let store = SqliteStore::in_memory().unwrap();
    publish_action(&store, 1);
    let calendar = matter_calendar();
    let id = "delayed.ics".to_owned();
    calendar
        .next_mutation
        .replace(Some(Ok(calendar::CalendarMutation::Unconfirmed {
            object_id: Some(id.clone()),
        })));
    let apply = || {
        let mut report = stagecoach_sync::run::Report {
            matter_set: Some("next".into()),
            ..Default::default()
        };
        stagecoach_sync::matters::apply(
            &calendar,
            &store,
            &FakeMail::default(),
            stagecoach_sync::matters::Config {
                event_calendar: None,
                lists: Some(stagecoach_matters::live::ListScope {
                    action: "Tasks",
                    waiting: "Waiting",
                    groups: &Default::default(),
                }),
                zone: "UTC",
                owners: &[],
                mem: &Default::default(),
            },
            false,
            &mut report,
        )
        .unwrap();
        stagecoach_sync::health::record_run(&store, &mut report, &Alerts::default()).unwrap();
        assert_eq!(report.exit_code(), 0);
        report
    };
    let first = apply();
    assert_eq!(first.warnings().len(), 1);
    assert!(first.warnings()[0].contains("deferred"));
    assert_eq!(
        stagecoach_cli::output::status(&store).unwrap()["last_run"]["warnings"],
        serde_json::json!(first.warnings())
    );
    assert_eq!(store.matter_inputs().unwrap().len(), 1);
    let proposal = store.calendar_changes().unwrap()[0]
        .proposed
        .clone()
        .unwrap();
    let mut event = proposal.event;
    event.id = id;
    event.revision = Some("r1".into());
    event.source = Some(proposal.source);
    calendar.events.borrow_mut().push(event);
    assert!(apply().warnings().is_empty());
    assert!(store.matter_inputs().unwrap().is_empty());
    assert_eq!(store.matters().unwrap().len(), 1);
    assert_eq!(
        store
            .calendar_changes()
            .unwrap()
            .iter()
            .filter(|c| c.operation == "create")
            .count(),
        1
    );
}

#[test]
fn failed_sync_preserves_recovery_notice_until_a_successful_run() {
    struct FlakyJudge(Cell<bool>);
    impl Judge for FlakyJudge {
        fn judge(&self, _: &Message, _: &[Correction]) -> Result<VerdictBody, JudgeError> {
            if self.0.get() {
                Err(JudgeError::Service("request timed out".into()))
            } else {
                Ok(body(Kind::UserAction, None))
            }
        }
        fn model(&self) -> String {
            "fixture".into()
        }
        fn policy_hash(&self) -> String {
            "fixture".into()
        }
    }

    let store = SqliteStore::in_memory().unwrap();
    store.put_setting("last_run", r#"{"exit_code":0}"#).unwrap();
    assert_eq!(
        stagecoach_cli::output::status(&store).unwrap()["last_run"]["consecutive_service_failures"],
        0
    );
    let mail = FakeMail::new([message(1)]);
    let judge = FlakyJudge(Cell::new(true));
    let alerts = Alerts::default();
    let run = |mail: &FakeMail, cfg: Config| {
        let mut report = run_sync(
            stagecoach_sync::Services {
                mail,
                store: &store,
                judge: &judge,
                scorer: &DisabledScorer,
                notify: &alerts,
            },
            &cfg,
            false,
            &[],
        );
        stagecoach_sync::health::record_run(&store, &mut report, &alerts).unwrap();
        (report.consecutive_service_failures, report.exit_code())
    };
    assert_eq!(run(&mail, cfg()), (1, 0));
    assert_eq!(run(&mail, cfg()), (2, 0));
    assert!(alerts.0.borrow().is_empty());
    assert_eq!(run(&mail, cfg()), (3, 1));
    assert_eq!(run(&FakeMail::new([]), cfg()), (3, 0));
    assert_eq!(alerts.0.borrow().as_slice(), &["Sync service failure"]);
    judge.0.set(false);
    assert_eq!(
        run(
            &mail,
            Config {
                failure_ratio: 2.0,
                ..cfg()
            }
        ),
        (3, 1)
    );
    assert_eq!(
        alerts.0.borrow().as_slice(),
        &["Sync service failure", "Sync failed"]
    );
    assert_eq!(run(&mail, cfg()), (0, 0));
    assert_eq!(run(&mail, cfg()), (0, 0));
    assert_eq!(
        alerts.0.borrow().as_slice(),
        &[
            "Sync service failure",
            "Sync failed",
            "Sync classifier recovered"
        ]
    );
}

#[test]
fn concurrent_summary_updates_do_not_lose_or_duplicate_alerts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sync.db");
    let connections: Vec<_> = (0..6).map(|_| SqliteStore::open(&path).unwrap()).collect();
    let barrier = std::sync::Barrier::new(connections.len());
    let mut observed = std::thread::scope(|scope| {
        let workers: Vec<_> = connections
            .into_iter()
            .map(|store| {
                let barrier = &barrier;
                scope.spawn(move || {
                    let mut report = stagecoach_sync::run::Report {
                        classifier: stagecoach_sync::run::ClassifierObservation::Outage,
                        service_failure: Some("timeout".into()),
                        failures: 1,
                        ..Default::default()
                    };
                    let alerts = Alerts::default();
                    barrier.wait();
                    stagecoach_sync::health::record_run(&store, &mut report, &alerts).unwrap();
                    (
                        report.consecutive_service_failures,
                        alerts.0.into_inner().len(),
                    )
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .collect::<Vec<_>>()
    });
    observed.sort_unstable();
    assert_eq!(observed, [(1, 0), (2, 0), (3, 1), (4, 0), (5, 0), (6, 1)]);
}

#[test]
fn mailbox_census_reconciles_deferred_mail_and_undoes_only_verified_cancellations() {
    use stagecoach_types::matter::State;
    let mail = FakeMail::new([message(1), message(2)]);
    let store = SqliteStore::in_memory().unwrap();
    let backend = matter_calendar();
    let judge = ScriptedJudge::new((1..=2).map(|i| (i, body(Kind::UserAction, None))));
    let run = |dry| {
        run_sync(
            stagecoach_sync::Services {
                mail: &mail,
                store: &store,
                judge: &judge,
                scorer: &DisabledScorer,
                notify: &Alerts::default(),
            },
            &Config {
                matters_enabled: true,
                ..cfg()
            },
            dry,
            &["Finance".into()],
        )
    };
    let apply = |dry, report: &mut stagecoach_sync::run::Report| {
        stagecoach_sync::matters::apply(
            &backend,
            &store,
            &mail,
            stagecoach_sync::matters::Config {
                event_calendar: None,
                lists: Some(stagecoach_matters::live::ListScope {
                    action: "Tasks",
                    waiting: "Waiting",
                    groups: &Default::default(),
                }),
                zone: "UTC",
                owners: &[],
                mem: &Default::default(),
            },
            dry,
            report,
        )
        .unwrap();
    };
    run(false);
    mail.remove(&message(2).envelope.at);
    mail.fail_list("Finance");
    apply(false, &mut run(false));
    assert_eq!(store.matter_inputs().unwrap().len(), 1);
    assert_eq!(backend.events.borrow().len(), 1);
    mail.fail_list("");
    apply(true, &mut run(true));
    assert_eq!(store.matter_inputs().unwrap().len(), 1);
    apply(false, &mut run(false));
    assert!(store.matter_inputs().unwrap().is_empty());
    assert_eq!(backend.events.borrow().len(), 1);

    let m = message(1);
    let mut at = m.envelope.at;
    for folder in [ARCHIVE, "Finance"] {
        mail.move_mail(&at, folder).unwrap();
        apply(false, &mut run(false));
        let record = store.matters().unwrap().pop().unwrap();
        assert_eq!(record.matter.state, State::Open);
        assert_eq!(record.cache.mails[0].folder.as_deref(), Some(folder));
        at = mail.find(folder, &m.envelope.key).unwrap().unwrap();
    }
    mail.move_mail(&at, TRASH).unwrap();
    mail.fail_list("Finance");
    apply(false, &mut run(false));
    assert_eq!(store.matters().unwrap()[0].matter.state, State::Open);
    mail.fail_list("");
    let mut dry = run(true);
    apply(true, &mut dry);
    assert!(dry
        .matter_plan
        .iter()
        .any(|s| s.starts_with("Cancel matter")));
    assert_eq!(store.matters().unwrap()[0].matter.state, State::Open);
    let mut live = run(false);
    apply(false, &mut live);
    assert_eq!(store.matters().unwrap()[0].matter.state, State::Cancelled);
    assert_eq!(
        backend.events.borrow()[0].status.as_deref(),
        Some("CANCELLED")
    );
    let rows = store.changes(live.matter_set.as_deref(), "cli").unwrap();
    assert_eq!(rows.len(), 2);
    stagecoach_matters::live::correct_run(
        &backend,
        &store,
        "Tasks",
        "Waiting",
        &Default::default(),
        "undo-deletion",
        &rows,
    )
    .unwrap();
    assert_eq!(store.matters().unwrap()[0].matter.state, State::Open);
    apply(false, &mut run(false));
    assert_eq!(store.matters().unwrap()[0].matter.state, State::Open);
    assert_ne!(
        backend.events.borrow()[0].status.as_deref(),
        Some("CANCELLED")
    );
}

#[test]
fn sync_trash_move_has_a_set_and_undo_restores_inbox() {
    let mail = FakeMail::new([message(1)]);
    let store = SqliteStore::in_memory().unwrap();
    let mut v = body(Kind::OptionalReading, None);
    let VerdictBody::Judged { suggest_delete, .. } = &mut v else {
        panic!()
    };
    *suggest_delete = true;
    let judge = ScriptedJudge::new([(1, v)]);
    let mut config = cfg();
    config.auto_move.allow_trash = true;
    let report = run_sync(
        stagecoach_sync::Services {
            mail: &mail,
            store: &store,
            judge: &judge,
            scorer: &DisabledScorer,
            notify: &Alerts::default(),
        },
        &config,
        false,
        &[],
    );
    assert_eq!(report.exit_code(), 0, "{:?}", report.errors);
    let key = message(1).envelope.key;
    assert!(mail.find(TRASH, &key).unwrap().is_some());
    let record = store.last_move(&key).unwrap().unwrap();
    assert!(record.set_id.is_some());
    assert_eq!(
        store
            .changes(record.set_id.as_deref(), "cli")
            .unwrap()
            .len(),
        1
    );
    Mover::new(&mail, &store, Vec::<String>::new())
        .undo(record.id, "cli")
        .unwrap();
    assert!(mail.find(INBOX, &key).unwrap().is_some());
    assert!(store.is_hands_off(&key).unwrap());
}

#[test]
fn calendar_intake_creates_private_events_alongside_action_and_reviews_sensitive_changes() {
    let m = message(1);
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::new([m.clone()]);
    let cal = matter_calendar();
    let mut v = body(Kind::UserAction, None);
    let VerdictBody::Judged {
        events, next_step, ..
    } = &mut v
    else {
        panic!()
    };
    *next_step = "Confirm booking".into();
    let visit = MailEventCandidate {
        title: "Visit".into(),
        start: "2026-12-11".into(),
        end: None,
        location: Some("Office".into()),
        confirmed: true,
        has_attendees: false,
        change_kind: EventChangeKind::Create,
    };
    events.extend([
        visit.clone(),
        MailEventCandidate {
            title: "Return flight".into(),
            ..visit.clone()
        },
        MailEventCandidate {
            has_attendees: true,
            ..visit.clone()
        },
        MailEventCandidate {
            change_kind: EventChangeKind::Reschedule,
            ..visit.clone()
        },
        MailEventCandidate {
            change_kind: EventChangeKind::Cancel,
            ..visit.clone()
        },
        MailEventCandidate {
            confirmed: false,
            ..visit
        },
    ]);
    let judge = ScriptedJudge::new([(1, v)]);
    let cfg = Config {
        matters_enabled: true,
        ..cfg()
    };
    let run = |dry| {
        run_sync(
            stagecoach_sync::Services {
                mail: &mail,
                store: &store,
                judge: &judge,
                scorer: &DisabledScorer,
                notify: &Alerts::default(),
            },
            &cfg,
            dry,
            &[],
        )
    };
    let apply = |dry, report: &mut stagecoach_sync::run::Report| {
        stagecoach_sync::matters::apply(
            &cal,
            &store,
            &mail,
            stagecoach_sync::matters::Config {
                event_calendar: Some("Tasks"),
                lists: Some(stagecoach_matters::live::ListScope {
                    action: "Tasks",
                    waiting: "Waiting",
                    groups: &Default::default(),
                }),
                zone: "UTC",
                owners: &[],
                mem: &Default::default(),
            },
            dry,
            report,
        )
        .unwrap()
    };
    let mut preview = run(true);
    apply(true, &mut preview);
    assert!(preview.errors.is_empty(), "{:?}", preview.errors);
    assert!(cal.events.borrow().is_empty());
    let mut live = run(false);
    let cached = store.verdict(&m.envelope.key).unwrap().unwrap();
    apply(false, &mut live);
    assert!(live.errors.is_empty(), "{:?}", live.errors);
    assert_eq!(preview.matter_plan, live.matter_plan);
    for reason in ["attendees", "reschedule", "cancellation", "unconfirmed"] {
        assert!(live.matter_plan.iter().any(|line| line.contains(reason)));
    }
    assert_eq!(cal.events.borrow().len(), 3);
    let set = live.matter_set.as_deref().unwrap();
    store.publish_matter_mail(&m, &cached).unwrap();
    let mut again = run(false);
    apply(false, &mut again);
    assert!(again.errors.is_empty(), "{:?}", again.errors);
    let receipts: Vec<_> = store
        .calendar_changes()
        .unwrap()
        .into_iter()
        .filter(|r| {
            r.proposed
                .as_ref()
                .is_some_and(|p| p.event.component == calendar::Component::Event)
        })
        .collect();
    assert_eq!(receipts.len(), 2);
    for r in receipts {
        let snapshot = r.proposed.unwrap();
        assert!(snapshot.source.contains("CLASS:PRIVATE"));
        assert!(snapshot.event.attendees.is_empty());
        assert_eq!(r.set_id.as_deref(), Some(set));
        stagecoach_journal::calendar::execute(
            &cal,
            &store,
            stagecoach_journal::calendar::Write::Undo(r.id),
        )
        .unwrap();
    }
    assert_eq!(cal.events.borrow().len(), 1);
}

#[test]
fn event_only_sync_creates_all_events_in_one_dedicated_event_set() {
    let mail = FakeMail::new([message(1), message(2)]);
    let store = SqliteStore::in_memory().unwrap();
    let cal = matter_calendar();
    let mut booking = body(Kind::Reference, None);
    let VerdictBody::Judged { events, .. } = &mut booking else {
        panic!()
    };
    for i in 0..21 {
        events.push(MailEventCandidate {
            title: format!("Visit {i}"),
            start: "2026-12-11T10:00:00+11:00".into(),
            end: Some("2026-12-11T10:30:00+11:00".into()),
            location: None,
            confirmed: true,
            has_attendees: false,
            change_kind: EventChangeKind::Create,
        });
    }
    let judge = ScriptedJudge::new([(1, booking), (2, body(Kind::UserAction, None))]);
    let config = Config {
        events_enabled: true,
        ..cfg()
    };
    let run = |dry| {
        run_sync(
            stagecoach_sync::Services {
                mail: &mail,
                store: &store,
                judge: &judge,
                scorer: &DisabledScorer,
                notify: &Alerts::default(),
            },
            &config,
            dry,
            &[],
        )
    };
    let apply = |dry, r: &mut stagecoach_sync::run::Report| {
        stagecoach_sync::matters::apply(
            &cal,
            &store,
            &mail,
            stagecoach_sync::matters::Config {
                lists: None,
                event_calendar: Some("Tasks"),
                zone: "UTC",
                owners: &[],
                mem: &Default::default(),
            },
            dry,
            r,
        )
        .unwrap();
        assert!(r.errors.is_empty(), "{:?}", r.errors);
    };
    let mut preview = run(true);
    assert_eq!(preview.preview_mails.len(), 1);
    assert!(preview.matter_set.is_none());
    assert!(preview
        .event_set
        .as_deref()
        .is_some_and(|s| s.starts_with("events-")));
    apply(true, &mut preview);
    assert!(cal.events.borrow().is_empty());
    let mut live = run(false);
    assert_eq!(store.matter_inputs().unwrap().len(), 1);
    apply(false, &mut live);
    assert_eq!(preview.matter_plan, live.matter_plan);
    assert_eq!(cal.events.borrow().len(), 21);
    assert_eq!(
        store
            .changes(live.event_set.as_deref(), "cli")
            .unwrap()
            .len(),
        21
    );
    assert!(store.matter_inputs().unwrap().is_empty());
    assert!(cal.todo_reads.borrow().is_empty());
}

#[test]
fn event_intake_caches_calendar_and_uids_across_pending_mails() {
    let mails: Vec<_> = (1..=3).map(message).collect();
    let mail = FakeMail::new(mails.clone());
    let store = SqliteStore::in_memory().unwrap();
    let cal = matter_calendar();
    let existing_uid = format!("stagecoach-mail-event-{}", mails[1].envelope.key.0);
    cal.events.borrow_mut().push(calendar::Event {
        uid: existing_uid.clone(),
        id: "existing-remote.ics".into(),
        calendar: "Tasks".into(),
        component: calendar::Component::Event,
        title: "Already on server".into(),
        start: Some(calendar::EventTime::DateTime("2026-12-11T10:00:00Z".into())),
        end: Some(calendar::EventTime::DateTime("2026-12-11T10:30:00Z".into())),
        timezone: Some("UTC".into()),
        location: None,
        description: None,
        busy: true,
        attendees: vec![],
        organizer: None,
        recurring: false,
        recurrence: None,
        recurrence_id: None,
        sequence: 0,
        status: None,
        transparency: None,
        due: None,
        completed: None,
        priority: None,
        revision: Some("\"r0\"".into()),
        source: None,
    });
    for (idx, m) in mails.iter().enumerate() {
        let mut b = body(Kind::Reference, None);
        let VerdictBody::Judged { events, .. } = &mut b else {
            panic!()
        };
        for c in 0..2 {
            events.push(MailEventCandidate {
                title: format!("Mail {} Event {c}", idx + 1),
                start: "2026-12-11T10:00:00Z".into(),
                end: Some("2026-12-11T10:30:00Z".into()),
                location: None,
                confirmed: true,
                has_attendees: false,
                change_kind: EventChangeKind::Create,
            });
        }
        let v = Verdict {
            key: m.envelope.key.clone(),
            body: b,
            model: "fixture".into(),
            policy: String::new(),
            at: 1794700800,
            score: None,
        };
        store.publish_matter_mail(m, &v).unwrap();
    }
    let mut report = stagecoach_sync::run::Report {
        event_set: Some("events-pass-1".into()),
        ..Default::default()
    };
    stagecoach_sync::matters::apply(
        &cal,
        &store,
        &mail,
        stagecoach_sync::matters::Config {
            lists: None,
            event_calendar: Some("Tasks"),
            zone: "UTC",
            owners: &[],
            mem: &Default::default(),
        },
        false,
        &mut report,
    )
    .unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(cal.calendar_reads.get(), 1);
    assert_eq!(cal.event_uid_reads.borrow().as_slice(), ["Tasks"]);
    // 1 pre-existing remote event + 5 newly created (1 duplicate remote UID skipped).
    assert_eq!(cal.events.borrow().len(), 6);
    assert_eq!(report.matter_plan.len(), 5);
    assert!(store.matter_inputs().unwrap().is_empty());

    // Re-publish mail 1 whose events are already recorded in the store:
    // calendars() resolves once, but event_uids() must not be called.
    let mut recorded_body = body(Kind::Reference, None);
    if let VerdictBody::Judged { events, .. } = &mut recorded_body {
        for c in 0..2 {
            events.push(MailEventCandidate {
                title: format!("Mail 1 Event {c}"),
                start: "2026-12-11T10:00:00Z".into(),
                end: Some("2026-12-11T10:30:00Z".into()),
                location: None,
                confirmed: true,
                has_attendees: false,
                change_kind: EventChangeKind::Create,
            });
        }
    }
    store
        .publish_matter_mail(
            &mails[0],
            &Verdict {
                key: mails[0].envelope.key.clone(),
                body: recorded_body,
                model: "fixture".into(),
                policy: String::new(),
                at: 1794700800,
                score: None,
            },
        )
        .unwrap();
    cal.calendar_reads.set(0);
    cal.event_uid_reads.borrow_mut().clear();
    let mut again = stagecoach_sync::run::Report {
        event_set: Some("events-pass-2".into()),
        ..Default::default()
    };
    stagecoach_sync::matters::apply(
        &cal,
        &store,
        &mail,
        stagecoach_sync::matters::Config {
            lists: None,
            event_calendar: Some("Tasks"),
            zone: "UTC",
            owners: &[],
            mem: &Default::default(),
        },
        false,
        &mut again,
    )
    .unwrap();
    assert!(again.errors.is_empty(), "{:?}", again.errors);
    assert_eq!(cal.calendar_reads.get(), 1);
    assert!(cal.event_uid_reads.borrow().is_empty());
}

#[test]
fn event_intake_skips_backend_without_valid_candidates_and_retries_transient_errors() {
    let mails: Vec<_> = (1..=3).map(message).collect();
    let mail = FakeMail::new(mails.clone());
    let store = SqliteStore::in_memory().unwrap();
    let cal = matter_calendar();

    // Mail with only a review-required candidate should never call calendars() or event_uids().
    let mut review_only = body(Kind::Reference, None);
    if let VerdictBody::Judged { events, .. } = &mut review_only {
        events.push(MailEventCandidate {
            title: "Tentative".into(),
            start: "2026-12-11T10:00:00Z".into(),
            end: Some("2026-12-11T10:30:00Z".into()),
            location: None,
            confirmed: false,
            has_attendees: false,
            change_kind: EventChangeKind::Create,
        });
    }
    store
        .publish_matter_mail(
            &mails[0],
            &Verdict {
                key: mails[0].envelope.key.clone(),
                body: review_only,
                model: "fixture".into(),
                policy: String::new(),
                at: 1794700800,
                score: None,
            },
        )
        .unwrap();
    let mut report = stagecoach_sync::run::Report {
        event_set: Some("events-review".into()),
        ..Default::default()
    };
    stagecoach_sync::matters::apply(
        &cal,
        &store,
        &mail,
        stagecoach_sync::matters::Config {
            lists: None,
            event_calendar: Some("Tasks"),
            zone: "UTC",
            owners: &[],
            mem: &Default::default(),
        },
        false,
        &mut report,
    )
    .unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(cal.calendar_reads.get(), 0);
    assert!(cal.event_uid_reads.borrow().is_empty());

    // Transient errors on calendars() or event_uids() must not be cached across mails.
    struct FlakyCalendar {
        inner: stagecoach_calendula::testing::FakeCalendar,
        fail_first_calendars: Cell<bool>,
        fail_first_uids: Cell<bool>,
    }
    impl calendar::CalendarBackend for FlakyCalendar {
        fn calendars(&self) -> Result<Vec<calendar::Calendar>, calendar::CalendarError> {
            if self.fail_first_calendars.replace(false) {
                return Err(calendar::CalendarError::Service(
                    "transient calendars".into(),
                ));
            }
            self.inner.calendars()
        }
        fn has_event_uid(
            &self,
            calendar: &str,
            uid: &str,
        ) -> Result<bool, calendar::CalendarError> {
            self.inner.has_event_uid(calendar, uid)
        }
        fn event_uids(
            &self,
            calendar: &str,
        ) -> Result<std::collections::HashSet<String>, calendar::CalendarError> {
            if self.fail_first_uids.replace(false) {
                return Err(calendar::CalendarError::Service("transient uids".into()));
            }
            self.inner.event_uids(calendar)
        }
        fn events(
            &self,
            calendar: &str,
            from: &str,
            to: &str,
        ) -> Result<Vec<calendar::Event>, calendar::CalendarError> {
            self.inner.events(calendar, from, to)
        }
        fn todos(&self, calendar: &str) -> Result<calendar::Census, calendar::CalendarError> {
            self.inner.todos(calendar)
        }
        fn get(
            &self,
            calendar: &str,
            id: &str,
        ) -> Result<calendar::Event, calendar::CalendarError> {
            self.inner.get(calendar, id)
        }
        fn get_object(
            &self,
            calendar: &str,
            id: &str,
        ) -> Result<calendar::CalendarObject, calendar::CalendarError> {
            self.inner.get_object(calendar, id)
        }
        fn create(
            &self,
            event: &calendar::Event,
            confirmed: bool,
        ) -> Result<calendar::CalendarMutation, calendar::CalendarError> {
            self.inner.create(event, confirmed)
        }
        fn update(
            &self,
            event: &calendar::Event,
            expected_revision: &str,
            confirmed: bool,
        ) -> Result<calendar::CalendarMutation, calendar::CalendarError> {
            self.inner.update(event, expected_revision, confirmed)
        }
        fn delete(
            &self,
            calendar: &str,
            id: &str,
            expected_revision: &str,
            confirmed: bool,
        ) -> Result<calendar::CalendarMutation, calendar::CalendarError> {
            self.inner
                .delete(calendar, id, expected_revision, confirmed)
        }
        fn free_busy(
            &self,
            from: &str,
            to: &str,
        ) -> Result<Vec<calendar::BusyInterval>, calendar::CalendarError> {
            self.inner.free_busy(from, to)
        }
    }

    for (idx, m) in mails.iter().enumerate() {
        let mut b = body(Kind::Reference, None);
        if let VerdictBody::Judged { events, .. } = &mut b {
            events.push(MailEventCandidate {
                title: format!("Flaky Event {}", idx + 1),
                start: "2026-12-11T10:00:00Z".into(),
                end: Some("2026-12-11T10:30:00Z".into()),
                location: None,
                confirmed: true,
                has_attendees: false,
                change_kind: EventChangeKind::Create,
            });
        }
        store
            .publish_matter_mail(
                m,
                &Verdict {
                    key: m.envelope.key.clone(),
                    body: b,
                    model: "fixture".into(),
                    policy: String::new(),
                    at: 1794700800,
                    score: None,
                },
            )
            .unwrap();
    }
    let flaky = FlakyCalendar {
        inner: matter_calendar(),
        fail_first_calendars: Cell::new(true),
        fail_first_uids: Cell::new(true),
    };
    let mut flaky_report = stagecoach_sync::run::Report {
        event_set: Some("events-flaky".into()),
        ..Default::default()
    };
    stagecoach_sync::matters::apply(
        &flaky,
        &store,
        &mail,
        stagecoach_sync::matters::Config {
            lists: None,
            event_calendar: Some("Tasks"),
            zone: "UTC",
            owners: &[],
            mem: &Default::default(),
        },
        false,
        &mut flaky_report,
    )
    .unwrap();
    // Mail 1 deferred on transient calendars(), mail 2 deferred on transient event_uids(),
    // mail 3 succeeded after retrying and caching both.
    assert_eq!(flaky_report.errors.len(), 2);
    assert_eq!(flaky.inner.events.borrow().len(), 1);
    assert_eq!(flaky.inner.calendar_reads.get(), 1);
    assert_eq!(flaky.inner.event_uid_reads.borrow().as_slice(), ["Tasks"]);
    assert_eq!(store.matter_inputs().unwrap().len(), 2);
}

#[test]
fn queued_event_requires_exact_readback_before_finishing_or_enabling_undo() {
    let m = message(1);
    let mail = FakeMail::new([m.clone()]);
    let store = SqliteStore::in_memory().unwrap();
    let cal = matter_calendar();
    let mut b = body(Kind::Reference, None);
    let VerdictBody::Judged { events, .. } = &mut b else {
        panic!()
    };
    events.push(MailEventCandidate {
        title: "Visit".into(),
        start: "2026-12-12".into(),
        end: None,
        location: None,
        confirmed: true,
        has_attendees: false,
        change_kind: EventChangeKind::Create,
    });
    let v = Verdict {
        body: b,
        key: m.envelope.key.clone(),
        model: "test".into(),
        policy: "test".into(),
        score: None,
        at: 0,
    };
    store.publish_matter_mail(&m, &v).unwrap();
    let apply = |dry| {
        let mut r = stagecoach_sync::run::Report {
            matter_set: Some("events-current".into()),
            ..Default::default()
        };
        stagecoach_sync::matters::apply(
            &cal,
            &store,
            &mail,
            stagecoach_sync::matters::Config {
                lists: None,
                event_calendar: Some("Tasks"),
                zone: "UTC",
                owners: &[],
                mem: &Default::default(),
            },
            dry,
            &mut r,
        )
        .unwrap();
        r
    };
    cal.next_mutation
        .replace(Some(Ok(calendar::CalendarMutation::Queued {
            object_id: "queued.ics".into(),
        })));
    assert!(!apply(false).errors.is_empty());
    assert!(!apply(false).errors.is_empty());
    assert_eq!(store.matter_inputs().unwrap().len(), 1);
    let receipts = store.calendar_changes().unwrap();
    assert_eq!(receipts.len(), 1);
    let snapshot = receipts[0].proposed.clone().unwrap();
    let mut observed = snapshot.event;
    observed.id = "queued.ics".into();
    observed.revision = Some("\"r1\"".into());
    observed.source = Some(snapshot.source);
    cal.events.borrow_mut().push(observed);
    assert!(apply(true).errors.is_empty());
    assert!(store.calendar_changes().unwrap()[0].undo.is_none());
    assert!(apply(false).errors.is_empty());
    assert!(store.matter_inputs().unwrap().is_empty());
    let verified = store.calendar_changes().unwrap();
    assert_eq!(verified.len(), 1);
    assert!(verified[0].undo.is_some());
    stagecoach_journal::calendar::execute(
        &cal,
        &store,
        stagecoach_journal::calendar::Write::Undo(verified[0].id),
    )
    .unwrap();
    store.publish_matter_mail(&m, &v).unwrap();
    assert!(apply(false).errors.is_empty());
    assert!(cal.events.borrow().is_empty());
}

#[test]
fn matter_location_misses_and_outages_scan_each_folder_once_per_pass() {
    for outage in [false, true] {
        let store = SqliteStore::in_memory().unwrap();
        for id in 0..23 {
            publish_action(&store, id);
        }
        let mail = CountedMail {
            inner: FakeMail::default(),
            calls: RefCell::default(),
            flag_on_refresh: false,
        };
        if outage {
            mail.inner.fail_list("Work");
        }
        let mut report = stagecoach_sync::run::Report {
            matter_set: Some("batch".into()),
            matter_inbox: Some(Default::default()),
            matter_folders: vec!["Work".into()],
            ..Default::default()
        };
        stagecoach_sync::matters::apply(
            &matter_calendar(),
            &store,
            &mail,
            stagecoach_sync::matters::Config {
                lists: Some(stagecoach_matters::live::ListScope {
                    action: "Tasks",
                    waiting: "Waiting",
                    groups: &Default::default(),
                }),
                event_calendar: None,
                zone: "UTC",
                owners: &[],
                mem: &Default::default(),
            },
            false,
            &mut report,
        )
        .unwrap();
        let calls = mail.calls.borrow();
        for folder in [ARCHIVE, "Work", INBOX] {
            assert_eq!(
                calls
                    .iter()
                    .filter(|(s, _)| s == &format!("list:{folder}"))
                    .count(),
                usize::from(folder != INBOX || !outage)
            );
        }
        assert!(!calls.iter().any(|(s, _)| s.starts_with("find:")));
        assert_eq!(
            store.matter_inputs().unwrap().len(),
            if outage { 23 } else { 0 }
        );
    }
}

#[test]
fn ticket_without_thread_headers_links_existing_matter() {
    use stagecoach_matters::live::{ListScope, Session};
    let store = SqliteStore::in_memory().unwrap();
    let cal = matter_calendar();
    let mut session = Session::open(
        &cal,
        &store,
        ListScope {
            action: "Tasks",
            waiting: "Waiting",
            groups: &Default::default(),
        },
        "ticket",
        false,
    )
    .unwrap();
    let day = "2026-12-26".parse().unwrap();
    for (i, ticket) in ["INC0686961", "CS1020403"].into_iter().enumerate() {
        let mut m = message(i * 2);
        m.envelope.subject = ticket.into();
        let mut v = Verdict {
            key: m.envelope.key.clone(),
            body: body(Kind::UserAction, None),
            at: 0,
            score: None,
            policy: "test".into(),
            model: "test".into(),
        };
        if let VerdictBody::Judged { next_step, .. } = &mut v.body {
            *next_step = "Check ticket".into()
        }
        session.intake(&m, &v, day, &[]).unwrap();
        assert_eq!(store.matters().unwrap().len(), i + 1);
        m.envelope.key = message(i * 2 + 1).envelope.key;
        v.key = m.envelope.key.clone();
        session.intake(&m, &v, day, &[]).unwrap();
        let rows = store.matters().unwrap();
        assert_eq!(rows.len(), i + 1);
        assert!(rows.iter().all(|r| r.matter.mails.len() == 2));
    }
}
