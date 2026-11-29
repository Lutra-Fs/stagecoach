use crate::{
    testing::{FakeMail, MoveFault},
    *,
};
use stagecoach_store::SqliteStore;
use stagecoach_types::*;
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{mpsc, Arc},
    time::Duration,
};

fn key() -> MailKey {
    MailKey("test@example.com".into())
}
fn message(folder: &str, flagged: bool) -> Message {
    Message {
        envelope: Envelope {
            key: key(),
            at: Location {
                folder: folder.into(),
                id: "17".into(),
            },
            from_name: "Sender".into(),
            from_addr: "sender@example.com".into(),
            subject: "test".into(),
            date: "2026-11-15T00:00:00Z".into(),
            seen: true,
            flagged,
            has_attachment: false,
        },
        list_id: None,
        in_reply_to: Vec::new(),
        references: Vec::new(),
        body_text: "body".into(),
        attachments: vec![],
    }
}
fn mover<'a>(mail: &'a FakeMail, store: &'a dyn Store) -> Mover<'a> {
    Mover::new(mail, store, ["Work"])
}
fn verdict() -> Verdict {
    Verdict {
        score: None,
        key: key(),
        body: VerdictBody::Unjudgeable {
            error: "invalid".into(),
            fail_count: 2,
            retry_after: 42,
        },
        model: "model".into(),
        policy: "policy".into(),
        at: 123,
    }
}
fn store_contract(store: &dyn Store) {
    assert_eq!(store.get_setting("last_run").unwrap(), None);
    store.put_setting("last_run", "first").unwrap();
    store.put_setting("last_run", "replacement 🦀").unwrap();
    store.put_setting("other", "separate").unwrap();
    assert_eq!(
        store.get_setting("last_run").unwrap().as_deref(),
        Some("replacement 🦀")
    );
    assert_eq!(
        store.get_setting("other").unwrap().as_deref(),
        Some("separate")
    );

    assert_eq!(store.verdict(&key()).unwrap(), None);
    assert!(store.recent_moves(5).unwrap().is_empty());
    let mut v = verdict();
    store.put_verdict(&v).unwrap();
    assert_eq!(store.verdict(&key()).unwrap(), Some(v.clone()));
    assert_eq!(store.unjudgeable().unwrap(), vec![v.clone()]);
    v.body = VerdictBody::Judged {
        kind: Kind::Reference,
        folder: Some("Work".into()),
        content_class: "general".into(),
        suggest_delete: false,
        next_step: "".into(),
        deadline: None,
        attachment_unread: true,
    };
    store.put_verdict(&v).unwrap();
    assert_eq!(store.verdict(&key()).unwrap(), Some(v));
    assert!(store.unjudgeable().unwrap().is_empty());
    assert!(!store.is_hands_off(&key()).unwrap());
    store.set_hands_off(&key(), 1).unwrap();
    store.set_hands_off(&key(), 2).unwrap();
    assert!(store.is_hands_off(&key()).unwrap());
    let first = store
        .begin_move(&key(), INBOX, ARCHIVE, "sync", 10, None, None, None)
        .unwrap();
    let record = store.get_move(first).unwrap().unwrap();
    assert_eq!(record.state, MoveState::Intent);
    assert_eq!(record.from, INBOX);
    assert_eq!(record.to, ARCHIVE);
    assert_eq!(record.via, "sync");
    assert_eq!(record.at, 10);
    assert_eq!(store.open_intents().unwrap(), vec![record]);
    assert!(store.finish_move(first, MoveState::Intent).is_err());
    store.finish_move(first, MoveState::Executed).unwrap();
    assert!(store.finish_move(first, MoveState::Rejected).is_err());
    assert!(store.finish_move(999, MoveState::Executed).is_err());
    let second = store
        .begin_move(&key(), ARCHIVE, INBOX, "cli", 11, Some(first), None, None)
        .unwrap();
    assert!(second > first);
    store.finish_move(second, MoveState::Executed).unwrap();
    assert_eq!(
        store.get_move(first).unwrap().unwrap().undone_by,
        Some(second)
    );
    assert_eq!(store.last_move(&key()).unwrap().unwrap().id, second);
    assert_eq!(store.recent_moves(1).unwrap()[0].id, second);
    assert!(store.recent_moves(0).unwrap().is_empty());
    assert!(store.open_intents().unwrap().is_empty());
}

#[test]
fn memory_store_contract() {
    store_contract(&SqliteStore::in_memory().unwrap());
}
#[test]
fn sqlite_store_contract_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    store_contract(&SqliteStore::open(&path).unwrap());
    let store = SqliteStore::open(&path).unwrap();
    assert!(store.is_hands_off(&key()).unwrap());
    assert_eq!(
        store.get_setting("last_run").unwrap().as_deref(),
        Some("replacement 🦀")
    );
    assert_eq!(store.recent_moves(10).unwrap().len(), 2);
    assert!(store.recent_moves(10).unwrap()[1].undone_by.is_some());
    assert!(store.verdict(&key()).unwrap().is_some());
    let db = rusqlite::Connection::open(path).unwrap();
    assert_eq!(
        db.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM verdicts", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
}
#[test]
fn future_schema_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("future.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.pragma_update(None, "user_version", 6).unwrap();
    assert!(SqliteStore::open(path)
        .err()
        .unwrap()
        .0
        .contains("recreate the database"));
}
#[test]
fn move_and_undo_resolve_new_uid() {
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::new([message(INBOX, false)]);
    let mover = mover(&mail, &store);
    let moved = mover.move_mail(&key(), INBOX, ARCHIVE, "sync").unwrap();
    assert_eq!(moved.state, MoveState::Executed);
    assert!(mail.find(INBOX, &key()).unwrap().is_none());
    assert_ne!(mail.find(ARCHIVE, &key()).unwrap().unwrap().id, "17");
    let undone = mover.undo(moved.move_id.unwrap(), "cli").unwrap();
    assert_eq!(undone.state, MoveState::Executed);
    assert_eq!(
        store
            .get_move(moved.move_id.unwrap())
            .unwrap()
            .unwrap()
            .undone_by,
        undone.move_id
    );
    assert!(mail.find(INBOX, &key()).unwrap().is_some());
    assert!(store.is_hands_off(&key()).unwrap());
    assert_eq!(
        mover.undo(moved.move_id.unwrap(), "cli").unwrap().state,
        MoveState::Rejected
    );
}
#[test]
fn undo_non_inbox_does_not_set_hands_off() {
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::new([message(ARCHIVE, false)]);
    let mover = mover(&mail, &store);
    let id = mover
        .move_mail(&key(), ARCHIVE, "Work", "cli")
        .unwrap()
        .move_id
        .unwrap();
    assert_eq!(mover.undo(id, "cli").unwrap().state, MoveState::Executed);
    assert!(!store.is_hands_off(&key()).unwrap());
}
#[test]
fn undo_invalid_records_is_rejected() {
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::default();
    let mover = mover(&mail, &store);
    assert_eq!(mover.undo(999, "cli").unwrap().state, MoveState::Rejected);
    for state in [
        MoveState::Intent,
        MoveState::Rejected,
        MoveState::Unverified,
    ] {
        let id = store
            .begin_move(&key(), INBOX, ARCHIVE, "sync", 1, None, None, None)
            .unwrap();
        if state != MoveState::Intent {
            store.finish_move(id, state).unwrap();
        }
        assert_eq!(mover.undo(id, "cli").unwrap().state, MoveState::Rejected);
    }
    assert!(!store.is_hands_off(&key()).unwrap());
}
#[test]
fn undo_failure_keeps_original_unmarked_and_protects_mail() {
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::new([message(INBOX, false)]);
    let mover = mover(&mail, &store);
    let id = mover
        .move_mail(&key(), INBOX, ARCHIVE, "sync")
        .unwrap()
        .move_id
        .unwrap();
    mail.script(MoveFault::Refuse);
    assert_eq!(mover.undo(id, "cli").unwrap().state, MoveState::Rejected);
    assert_eq!(store.get_move(id).unwrap().unwrap().undone_by, None);
    assert!(store.is_hands_off(&key()).unwrap());
    assert_eq!(mover.undo(id, "cli").unwrap().state, MoveState::Executed);
}
#[test]
fn flagged_inbox_mail_stays() {
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::new([message(INBOX, true)]);
    assert_eq!(
        mover(&mail, &store)
            .move_mail(&key(), INBOX, ARCHIVE, "sync")
            .unwrap()
            .state,
        MoveState::Rejected
    );
    assert!(mail.find(INBOX, &key()).unwrap().is_some());
    assert_eq!(store.recent_moves(10).unwrap().len(), 1);
    assert!(store.open_intents().unwrap().is_empty());
}
#[test]
fn flagged_mail_outside_inbox_can_move() {
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::new([message(ARCHIVE, true)]);
    assert_eq!(
        mover(&mail, &store)
            .move_mail(&key(), ARCHIVE, INBOX, "cli")
            .unwrap()
            .state,
        MoveState::Executed
    );
}
#[test]
fn missing_source_records_only_rejection() {
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::new([message(ARCHIVE, false)]);
    assert_eq!(
        mover(&mail, &store)
            .move_mail(&key(), INBOX, ARCHIVE, "sync")
            .unwrap()
            .state,
        MoveState::Rejected
    );
    assert_eq!(store.recent_moves(10).unwrap().len(), 1);
    assert!(store.open_intents().unwrap().is_empty());
}
#[test]
fn invalid_and_identical_folders_are_rejected() {
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::new([message(INBOX, false)]);
    for (from, to) in [(INBOX, "Typo"), ("Typo", ARCHIVE), (INBOX, INBOX)] {
        assert_eq!(
            mover(&mail, &store)
                .move_mail(&key(), from, to, "cli")
                .unwrap()
                .state,
            MoveState::Rejected
        );
    }
    assert!(mail.find(INBOX, &key()).unwrap().is_some());
    assert_eq!(
        mover(&mail, &store)
            .move_mail(&key(), INBOX, "Work", "cli")
            .unwrap()
            .state,
        MoveState::Executed
    );
}
#[test]
fn duplicate_destination_is_rejected_before_backend_move() {
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::new([message(INBOX, false), message(ARCHIVE, false)]);
    assert_eq!(
        mover(&mail, &store)
            .move_mail(&key(), INBOX, ARCHIVE, "cli")
            .unwrap()
            .state,
        MoveState::Rejected
    );
    assert!(mail.find(INBOX, &key()).unwrap().is_some());
}
#[test]
fn backend_faults_are_verified() {
    for (fault, expected) in [
        (MoveFault::Refuse, MoveState::Rejected),
        (MoveFault::Lose, MoveState::Unverified),
        (MoveFault::Noop, MoveState::Rejected),
        (MoveFault::Copy, MoveState::Unverified),
    ] {
        let store = SqliteStore::in_memory().unwrap();
        let mail = FakeMail::new([message(INBOX, false)]);
        mail.script(fault);
        assert_eq!(
            mover(&mail, &store)
                .move_mail(&key(), INBOX, ARCHIVE, "sync")
                .unwrap()
                .state,
            expected
        );
        assert_eq!(store.recent_moves(1).unwrap()[0].state, expected);
        assert!(store.open_intents().unwrap().is_empty());
    }
}
#[test]
fn service_errors_are_loud_and_reconcilable() {
    for (fault, expected) in [
        (MoveFault::ServiceBefore, MoveState::Rejected),
        (MoveFault::ServiceAfter, MoveState::Executed),
    ] {
        let store = SqliteStore::in_memory().unwrap();
        let mail = FakeMail::new([message(INBOX, false)]);
        mail.script(fault);
        let mover = mover(&mail, &store);
        assert!(matches!(
            mover.move_mail(&key(), INBOX, ARCHIVE, "sync"),
            Err(MoveError::Backend(BackendError::Service(_)))
        ));
        assert_eq!(store.open_intents().unwrap().len(), 1);
        assert_eq!(mover.reconcile().unwrap()[0].state, expected);
    }
}
#[test]
fn read_errors_do_not_guess_move_outcomes() {
    for fail_after in [0, 1, 2, 3] {
        let store = SqliteStore::in_memory().unwrap();
        let mail = FakeMail::new([message(INBOX, false)]);
        mail.fail_find_after(fail_after);
        let mover = mover(&mail, &store);
        assert!(mover.move_mail(&key(), INBOX, ARCHIVE, "sync").is_err());
        assert_eq!(
            store.open_intents().unwrap().len(),
            usize::from(fail_after >= 2)
        );
        if fail_after >= 2 {
            assert_eq!(mover.reconcile().unwrap()[0].state, MoveState::Executed);
        } else {
            assert!(store.recent_moves(10).unwrap().is_empty());
        }
    }
}
#[test]
fn reconciliation_covers_all_locations_and_is_idempotent() {
    for (source, destination, expected) in [
        (true, false, MoveState::Rejected),
        (false, true, MoveState::Executed),
        (false, false, MoveState::Unverified),
        (true, true, MoveState::Unverified),
    ] {
        let store = SqliteStore::in_memory().unwrap();
        let mail = FakeMail::default();
        if source {
            mail.insert(message(INBOX, false));
        }
        if destination {
            mail.insert(message(ARCHIVE, false));
        }
        store
            .begin_move(&key(), INBOX, ARCHIVE, "sync", 1, None, None, None)
            .unwrap();
        let mover = mover(&mail, &store);
        assert_eq!(mover.reconcile().unwrap()[0].state, expected);
        assert!(mover.reconcile().unwrap().is_empty());
        assert_eq!(mail.find(INBOX, &key()).unwrap().is_some(), source);
        assert_eq!(mail.find(ARCHIVE, &key()).unwrap().is_some(), destination);
    }
}
#[test]
fn reconciliation_failure_preserves_intent() {
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::default();
    store
        .begin_move(&key(), INBOX, ARCHIVE, "sync", 1, None, None, None)
        .unwrap();
    mail.fail_find_after(1);
    assert!(mover(&mail, &store).reconcile().is_err());
    assert_eq!(store.open_intents().unwrap().len(), 1);
}

fn crash_and_reopen(fault: Option<MoveFault>, expected: MoveState) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crash.db");
    let mail = FakeMail::new([message(INBOX, false)]);
    if let Some(fault) = fault {
        mail.script(fault);
    } else {
        mail.crash_before_finish();
    }
    {
        let store = SqliteStore::open(&path).unwrap();
        assert!(catch_unwind(AssertUnwindSafe(|| mover(&mail, &store)
            .with_set(Some("automatic-before-crash"), Some("Automatic sorting"))
            .move_mail(&key(), INBOX, ARCHIVE, "sync")))
        .is_err());
        let intents = store.open_intents().unwrap();
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].set_id.as_deref(), Some("automatic-before-crash"));
        assert_eq!(intents[0].label.as_deref(), Some("Automatic sorting"));
    }
    let store = SqliteStore::open(&path).unwrap();
    let outcomes = mover(&mail, &store)
        .with_set(Some("later-run"), None)
        .reconcile()
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].state, expected);
    assert!(store.open_intents().unwrap().is_empty());
    let rows = store
        .changes(Some("automatic-before-crash"), "owner")
        .unwrap();
    assert_eq!(rows.len(), 1);
    let ChangeRecord::Move(row) = &rows[0] else {
        panic!("expected move")
    };
    assert_eq!(row.state, expected);
    assert_eq!(row.label.as_deref(), Some("Automatic sorting"));
    assert!(store
        .changes(Some("later-run"), "owner")
        .unwrap()
        .is_empty());
}
#[test]
fn crash_after_intent_recovers() {
    crash_and_reopen(Some(MoveFault::CrashBefore), MoveState::Rejected);
}
#[test]
fn crash_after_backend_recovers() {
    crash_and_reopen(Some(MoveFault::CrashAfter), MoveState::Executed);
}
#[test]
fn crash_before_finish_recovers() {
    crash_and_reopen(None, MoveState::Executed);
}
#[test]
fn crash_during_undo_keeps_hands_off() {
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::new([message(INBOX, false)]);
    let mover = mover(&mail, &store);
    let id = mover
        .move_mail(&key(), INBOX, ARCHIVE, "sync")
        .unwrap()
        .move_id
        .unwrap();
    mail.script(MoveFault::CrashAfter);
    assert!(catch_unwind(AssertUnwindSafe(|| mover.undo(id, "cli"))).is_err());
    assert!(store.is_hands_off(&key()).unwrap());
    assert_eq!(mover.reconcile().unwrap()[0].state, MoveState::Executed);
    assert!(store.get_move(id).unwrap().unwrap().undone_by.is_some());
}

fn thread_contention<S: Store + Send + Sync + 'static>(first: Arc<S>, second: Arc<S>) {
    let guard = first.lock().unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (acquired_tx, acquired_rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        let _guard = second.lock().unwrap();
        acquired_tx.send(()).unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(acquired_rx
        .recv_timeout(Duration::from_millis(100))
        .is_err());
    // The operation lock must not prevent committing its own write-ahead intent.
    first
        .begin_move(&key(), INBOX, ARCHIVE, "test", 1, None, None, None)
        .unwrap();
    drop(guard);
    acquired_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    thread.join().unwrap();
}
#[test]
fn memory_lock_contends_across_threads() {
    let store = Arc::new(SqliteStore::in_memory().unwrap());
    thread_contention(store.clone(), store);
}
#[test]
fn sqlite_lock_contends_across_connections() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock.db");
    thread_contention(
        Arc::new(SqliteStore::open(&path).unwrap()),
        Arc::new(SqliteStore::open(&path).unwrap()),
    );
}
#[test]
fn lock_child_process() {
    let Some(path) = std::env::var_os("STAGECOACH_TEST_LOCK_DB") else {
        return;
    };
    let path = std::path::PathBuf::from(path);
    let store = SqliteStore::open(&path).unwrap();
    std::fs::write(path.with_extension("ready"), b"ready").unwrap();
    let _guard = store.lock().unwrap();
    std::fs::write(path.with_extension("acquired"), b"acquired").unwrap();
    if std::env::var_os("STAGECOACH_TEST_KILL_LOCK_HOLDER").is_some() {
        loop {
            std::thread::park();
        }
    }
}
#[test]
fn sqlite_lock_contends_across_processes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("process.db");
    let store = SqliteStore::open(&path).unwrap();
    let guard = store.lock().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::lock_child_process", "--nocapture"])
        .env("STAGECOACH_TEST_LOCK_DB", &path)
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !path.with_extension("ready").exists() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not start");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(100));
    assert!(!path.with_extension("acquired").exists());
    drop(guard);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not acquire released lock");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(path.with_extension("acquired").exists());
}
#[test]
fn concurrent_moves_recheck_source_under_lock() {
    let store = Arc::new(SqliteStore::in_memory().unwrap());
    let mail = Arc::new(FakeMail::new([message(INBOX, false)]));
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let store = store.clone();
            let mail = mail.clone();
            std::thread::spawn(move || {
                mover(&mail, &*store)
                    .move_mail(&key(), INBOX, ARCHIVE, "sync")
                    .unwrap()
            })
        })
        .collect();
    let outcomes: Vec<_> = threads
        .into_iter()
        .map(|t| t.join().unwrap().state)
        .collect();
    assert_eq!(
        outcomes
            .iter()
            .filter(|s| **s == MoveState::Executed)
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|s| **s == MoveState::Rejected)
            .count(),
        1
    );
}

#[test]
fn unsupported_schema_table_is_not_modified() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("future.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE schema_version(version INTEGER); INSERT INTO schema_version VALUES(4);",
    )
    .unwrap();
    // Old version 1 must not be mistaken for the new squashed version 1.
    for version in [0, 1] {
        db.pragma_update(None, "user_version", version).unwrap();
        for result in [SqliteStore::open(&path), SqliteStore::open_read_only(&path)] {
            assert!(result.err().unwrap().0.contains("recreate the database"));
        }
        assert_eq!(
            db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            version
        );
        assert_eq!(
            db.query_row("SELECT version FROM schema_version", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            4
        );
    }
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name='moves'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn fake_mail_lists_newest_first_with_limit_and_folder_filter() {
    let mut older = message(INBOX, false);
    older.envelope.at.id = "old".into();
    older.envelope.date = "2026-11-14T00:00:00Z".into();
    let newer = message(INBOX, true);
    let mail = FakeMail::new([newer.clone(), message(ARCHIVE, false), older.clone()]);
    assert_eq!(
        mail.list(INBOX, 10).unwrap(),
        vec![newer.envelope.clone(), older.envelope]
    );
    assert_eq!(mail.list(INBOX, 1).unwrap(), vec![newer.envelope]);
    assert!(mail.list(INBOX, 0).unwrap().is_empty());
    assert!(mail.list("missing", 10).unwrap().is_empty());
}

#[test]
fn fake_mail_folders_include_defaults_and_deduplicate_configured_folders() {
    let mut second = message("Work", false);
    second.envelope.at.id = "second".into();
    let mail = FakeMail::new([message("Work", false), second, message(INBOX, false)]);
    assert_eq!(mail.folders().unwrap(), vec![ARCHIVE, INBOX, TRASH, "Work"]);
    assert_eq!(
        FakeMail::default().folders().unwrap(),
        vec![ARCHIVE, INBOX, TRASH]
    );
}

#[test]
fn process_death_releases_operation_lock_and_preserves_committed_intent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("death.db");
    let store = SqliteStore::open(&path).unwrap();
    let id = store
        .begin_move(&key(), INBOX, ARCHIVE, "sync", 1, None, None, None)
        .unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::lock_child_process", "--nocapture"])
        .env("STAGECOACH_TEST_LOCK_DB", &path)
        .env("STAGECOACH_TEST_KILL_LOCK_HOLDER", "1")
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !path.with_extension("acquired").exists() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not acquire lock");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let store = SqliteStore::open(path).unwrap();
        let mail = FakeMail::new([message(ARCHIVE, false)]);
        let outcomes = mover(&mail, &store).reconcile().unwrap();
        tx.send(outcomes).unwrap();
    });
    let outcomes = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("killed process must release lock");
    thread.join().unwrap();
    assert_eq!(outcomes[0].move_id, Some(id));
    assert_eq!(outcomes[0].state, MoveState::Executed);
}

#[test]
fn failed_forward_completion_preserves_intent_for_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("write-failure.db");
    let mail = FakeMail::new([message(INBOX, false)]);
    let store = SqliteStore::open(&path).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_finish BEFORE UPDATE OF state ON moves BEGIN SELECT RAISE(ABORT, 'injected completion failure'); END;").unwrap();
    assert!(matches!(
        mover(&mail, &store).move_mail(&key(), INBOX, ARCHIVE, "sync"),
        Err(MoveError::Store(_))
    ));
    assert_eq!(store.open_intents().unwrap().len(), 1);
    drop(store);
    db.execute_batch("DROP TRIGGER refuse_finish").unwrap();
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(
        mover(&mail, &store).reconcile().unwrap()[0].state,
        MoveState::Executed
    );
}

#[test]
fn fake_mail_orders_by_instant_across_offsets_before_applying_limit() {
    let dates = [
        ("older", "2026-11-15T10:00:00+11:00"),
        ("newer", "2026-11-15T00:00:00Z"),
        ("newest", "2026-11-14T20:30:00-04:00"),
    ];
    let mail = FakeMail::new(dates.into_iter().map(|(id, date)| {
        let mut value = message(INBOX, false);
        value.envelope.at.id = id.into();
        value.envelope.date = date.into();
        value
    }));
    for limit in 0..=3 {
        let ids: Vec<_> = mail
            .list(INBOX, limit)
            .unwrap()
            .into_iter()
            .map(|e| e.at.id)
            .collect();
        assert_eq!(ids, ["newest", "newer", "older"][..limit]);
    }
    // The exact two-message scenario from the review.
    let mail = FakeMail::new(dates[..2].iter().map(|(id, date)| {
        let mut value = message(INBOX, false);
        value.envelope.at.id = (*id).into();
        value.envelope.date = (*date).into();
        value
    }));
    assert_eq!(mail.list(INBOX, 1).unwrap()[0].at.id, "newer");
}

#[test]
fn fake_mail_preserves_fractional_seconds_and_ties_by_id() {
    let dates = [
        ("a", "2026-11-15T11:00:00.1+11:00"),
        ("z", "2026-11-15T00:00:00.100Z"),
        ("b", "2026-11-15T00:00:00.101Z"),
    ];
    let mail = FakeMail::new(dates.into_iter().map(|(id, date)| {
        let mut value = message(INBOX, false);
        value.envelope.at.id = id.into();
        value.envelope.date = date.into();
        value
    }));
    let listed = mail.list(INBOX, 3).unwrap();
    assert_eq!(
        listed.iter().map(|e| e.at.id.as_str()).collect::<Vec<_>>(),
        vec!["b", "z", "a"]
    );
    assert_eq!(listed[2].date, dates[0].1);
}

#[test]
fn fake_mail_invalid_fixture_date_returns_actionable_error() {
    let mut value = message(INBOX, false);
    value.envelope.date = "not a date".into();
    let mail = FakeMail::new([value]);
    let error = mail.list(INBOX, 1).unwrap_err().to_string();
    assert!(error.contains("Inbox:17"));
    assert!(error.contains("RFC 3339 fixture date"));
    assert!(mail.list(ARCHIVE, 1).unwrap().is_empty());
}

#[test]
fn fake_mail_accepts_unknown_dates_and_rejects_ambiguous_keys() {
    let known = message(INBOX, false);
    let mut unknown = known.clone();
    unknown.envelope.at.id = "unknown".into();
    unknown.envelope.date.clear();
    let mail = FakeMail::new([unknown, known.clone()]);
    let rows = mail.list(INBOX, usize::MAX).unwrap();
    assert_eq!(rows[0], known.envelope);
    assert_eq!(rows[1].date, "");
    assert!(mail.find(INBOX, &known.envelope.key).is_err());
    mail.remove(&rows[1].at);
    assert_eq!(
        mail.find(INBOX, &known.envelope.key).unwrap(),
        Some(known.envelope.at)
    );
}

#[test]
fn read_only_cannot_change_source_state_or_create_missing_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("snapshot.db");
    drop(SqliteStore::open_read_only(&path).unwrap());
    assert!(!path.exists());
    let key = message(INBOX, false).envelope.key;
    let store = SqliteStore::open(&path).unwrap();
    let id = store
        .begin_move(&key, INBOX, ARCHIVE, "sync", 0, None, None, None)
        .unwrap();
    let snapshot = SqliteStore::open_read_only(&path).unwrap();
    assert!(snapshot.finish_move(id, MoveState::Rejected).is_err());
    assert!(snapshot.set_hands_off(&key, 1).is_err());
    assert_eq!(
        store.get_move(id).unwrap().unwrap().state,
        MoveState::Intent
    );
    assert!(!store.is_hands_off(&key).unwrap());
}

#[test]
fn rejected_insert_failure_or_crash_never_fabricates_execution() {
    for boundary in ["BEFORE", "AFTER", "committed"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reject.db");
        let mail = FakeMail::new([message(ARCHIVE, false)]);
        let store = SqliteStore::open(&path).unwrap();
        let db = rusqlite::Connection::open(&path).unwrap();
        if boundary != "committed" {
            db.execute_batch(&format!(
                "CREATE TRIGGER fail_rejection {boundary} INSERT ON moves
                BEGIN SELECT RAISE(ABORT, 'injected rejection failure'); END;"
            ))
            .unwrap();
            assert!(mover(&mail, &store)
                .move_mail(&key(), INBOX, ARCHIVE, "cli")
                .is_err());
            db.execute_batch("DROP TRIGGER fail_rejection").unwrap();
        } else {
            assert!(catch_unwind(AssertUnwindSafe(|| {
                assert_eq!(
                    mover(&mail, &store)
                        .move_mail(&key(), INBOX, ARCHIVE, "cli")
                        .unwrap()
                        .state,
                    MoveState::Rejected
                );
                panic!("crash immediately after rejection commit");
            }))
            .is_err());
        }
        drop(store);
        let store = SqliteStore::open(&path).unwrap();
        assert!(mover(&mail, &store).reconcile().unwrap().is_empty());
        let records = store.recent_moves(10).unwrap();
        assert_eq!(records.len(), usize::from(boundary == "committed"));
        for record in records {
            assert_eq!(record.state, MoveState::Rejected);
            assert_eq!(
                mover(&mail, &store).undo(record.id, "cli").unwrap().state,
                MoveState::Rejected
            );
        }
        assert!(mail.find(ARCHIVE, &key()).unwrap().is_some());
        assert!(mail.find(INBOX, &key()).unwrap().is_none());
    }
}

#[test]
fn undo_crash_windows_reopen_and_remain_single_use() {
    for boundary in [
        "after_intent",
        "after_backend",
        "before_finish",
        "during_finish",
        "after_commit",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("undo.db");
        let mail = FakeMail::new([message(INBOX, false)]);
        let store = SqliteStore::open(&path).unwrap();
        let original = mover(&mail, &store)
            .move_mail(&key(), INBOX, ARCHIVE, "sync")
            .unwrap()
            .move_id
            .unwrap();
        let db = rusqlite::Connection::open(&path).unwrap();
        match boundary {
            "after_intent" => mail.script(MoveFault::CrashBefore),
            "after_backend" => mail.script(MoveFault::CrashAfter),
            "before_finish" => mail.crash_before_finish(),
            // The reverse state UPDATE has run, but marking the original fails.
            "during_finish" => db
                .execute_batch(
                    "CREATE TRIGGER fail_link BEFORE UPDATE OF undone_by ON moves
                BEGIN SELECT RAISE(ABORT, 'injected link failure'); END;",
                )
                .unwrap(),
            _ => {}
        }
        if boundary == "during_finish" {
            assert!(mover(&mail, &store).undo(original, "cli").is_err());
            assert_eq!(store.get_move(original).unwrap().unwrap().undone_by, None);
            assert_eq!(store.open_intents().unwrap().len(), 1);
            db.execute_batch("DROP TRIGGER fail_link").unwrap();
        } else {
            assert!(catch_unwind(AssertUnwindSafe(|| {
                mover(&mail, &store).undo(original, "cli").unwrap();
                panic!("crash immediately after reverse completion commit");
            }))
            .is_err());
        }
        assert!(store.is_hands_off(&key()).unwrap());
        drop(store);
        let store = SqliteStore::open(&path).unwrap();
        let reverse = store.last_move(&key()).unwrap().unwrap();
        assert_eq!(reverse.reverses, Some(original));
        if boundary != "after_commit" {
            // Even if somebody restores the reverse source, a pending reverse blocks a retry.
            assert_eq!(
                mover(&mail, &store).undo(original, "cli").unwrap().state,
                MoveState::Rejected
            );
        } else {
            assert_eq!(
                store.get_move(original).unwrap().unwrap().undone_by,
                Some(reverse.id)
            );
        }
        mover(&mail, &store).reconcile().unwrap();
        if boundary == "after_intent" {
            assert_eq!(
                store.get_move(reverse.id).unwrap().unwrap().state,
                MoveState::Rejected
            );
            assert_eq!(store.get_move(original).unwrap().unwrap().undone_by, None);
            assert_eq!(
                mover(&mail, &store).undo(original, "cli").unwrap().state,
                MoveState::Executed
            );
        }
        assert!(store
            .get_move(original)
            .unwrap()
            .unwrap()
            .undone_by
            .is_some());
        let at = mail.find(INBOX, &key()).unwrap().unwrap();
        mail.move_mail(&at, ARCHIVE).unwrap();
        // CrashBefore proves the rejected retry never invokes the backend.
        mail.script(MoveFault::CrashBefore);
        assert_eq!(
            mover(&mail, &store).undo(original, "cli").unwrap().state,
            MoveState::Rejected
        );
        assert!(mail.find(ARCHIVE, &key()).unwrap().is_some());
        assert!(store.open_intents().unwrap().is_empty());
    }
}

#[test]
fn store_validates_reverse_identity_and_blocks_pending_duplicates() {
    let store = SqliteStore::in_memory().unwrap();
    let original = store
        .begin_move(&key(), INBOX, ARCHIVE, "sync", 1, None, None, None)
        .unwrap();
    assert!(store
        .begin_move(&key(), ARCHIVE, INBOX, "cli", 2, Some(original), None, None)
        .is_err());
    store.finish_move(original, MoveState::Executed).unwrap();
    for (k, from, to, id) in [
        (MailKey("other".into()), ARCHIVE, INBOX, original),
        (key(), INBOX, ARCHIVE, original),
        (key(), ARCHIVE, INBOX, 999),
    ] {
        assert!(store
            .begin_move(&k, from, to, "cli", 2, Some(id), None, None)
            .is_err());
    }
    let reverse = store
        .begin_move(&key(), ARCHIVE, INBOX, "cli", 2, Some(original), None, None)
        .unwrap();
    assert!(store
        .begin_move(&key(), ARCHIVE, INBOX, "cli", 3, Some(original), None, None)
        .is_err());
    store.finish_move(reverse, MoveState::Rejected).unwrap();
    let retry = store
        .begin_move(&key(), ARCHIVE, INBOX, "cli", 4, Some(original), None, None)
        .unwrap();
    store.finish_move(retry, MoveState::Executed).unwrap();
    assert!(store
        .begin_move(&key(), ARCHIVE, INBOX, "cli", 5, Some(original), None, None)
        .is_err());
}

#[test]
fn owner_examples_are_derived_bounded_and_use_prior_verdict() {
    let store = SqliteStore::in_memory().unwrap();
    let mut v = verdict();
    v.at = 0;
    v.body = VerdictBody::Judged {
        kind: Kind::Reference,
        folder: None,
        content_class: "general".into(),
        suggest_delete: false,
        next_step: String::new(),
        deadline: None,
        attachment_unread: false,
    };
    store.put_verdict(&v).unwrap();
    let automatic = store
        .begin_move(&key(), INBOX, ARCHIVE, "sync", 1, None, None, None)
        .unwrap();
    store.finish_move(automatic, MoveState::Executed).unwrap();
    assert!(store.recent_corrections(20).unwrap().is_empty());
    let reverse = store
        .begin_move(
            &key(),
            ARCHIVE,
            INBOX,
            "cli",
            2,
            Some(automatic),
            None,
            None,
        )
        .unwrap();
    assert!(store.recent_corrections(20).unwrap().is_empty());
    store.finish_move(reverse, MoveState::Executed).unwrap();
    let manual = store
        .begin_move(&key(), INBOX, "Work", "mcp", 3, None, None, None)
        .unwrap();
    store.finish_move(manual, MoveState::Executed).unwrap();
    for state in [MoveState::Rejected, MoveState::Unverified] {
        let id = store
            .begin_move(&key(), INBOX, ARCHIVE, "cli", 4, None, None, None)
            .unwrap();
        store.finish_move(id, state).unwrap();
    }
    let id = store
        .begin_move(
            &MailKey("no-verdict".into()),
            INBOX,
            ARCHIVE,
            "cli",
            5,
            None,
            None,
            None,
        )
        .unwrap();
    store.finish_move(id, MoveState::Executed).unwrap();
    // A later classification must not rewrite the evidence of the earlier override.
    v.at = 6;
    v.body = VerdictBody::Unjudgeable {
        error: "later".into(),
        fail_count: 1,
        retry_after: 7,
    };
    store.put_verdict(&v).unwrap();
    let examples = store.recent_corrections(20).unwrap();
    assert_eq!(examples.len(), 2);
    assert_eq!(examples[0].at, 3);
    assert_eq!(examples[0].was, Some(Kind::Reference));
    assert!(examples[0]
        .note
        .contains("manually moved mail from Inbox to Work"));
    assert!(examples[1]
        .note
        .contains("undid an automatic move from Archive to Inbox"));
    assert_eq!(store.recent_corrections(1).unwrap(), examples[..1]);
    assert!(store.recent_corrections(0).unwrap().is_empty());
}

#[test]
fn every_new_move_refuses_an_unrelated_open_intent() {
    for authorized in [false, true] {
        let store = SqliteStore::in_memory().unwrap();
        let mail = FakeMail::new([message(INBOX, false)]);
        store
            .begin_move(
                &MailKey("other".into()),
                INBOX,
                ARCHIVE,
                "sync",
                0,
                None,
                None,
                None,
            )
            .unwrap();
        let mover = mover(&mail, &store);
        let result = if authorized {
            mover.move_authorized::<MoveError>(&key(), INBOX, ARCHIVE, "sync", &mut || {
                panic!("must refuse before authorizing")
            })
        } else {
            mover.move_mail(&key(), INBOX, ARCHIVE, "cli")
        };
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("pending moves need reconciliation"));
        assert!(mail.find(INBOX, &key()).unwrap().is_some());
        assert_eq!(store.recent_moves(10).unwrap().len(), 1);
    }
}

#[test]
fn unsupported_versions_refuse_read_and_write_without_migration() {
    for version in [0, 2, 3, 4, 5, 99] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE old_state(value TEXT); INSERT INTO old_state VALUES ('keep');",
        )
        .unwrap();
        db.pragma_update(None, "user_version", version).unwrap();
        for result in [SqliteStore::open(&path), SqliteStore::open_read_only(&path)] {
            assert!(result.err().unwrap().0.contains("recreate the database"));
        }
        assert_eq!(
            db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            version
        );
        assert_eq!(
            db.query_row("SELECT value FROM old_state", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "keep"
        );
    }
}

#[test]
fn correction_verdict_is_fixed_at_intent_despite_delayed_publication() {
    for published_at in [90, 100, 110, 120] {
        for reverse in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("publication.db");
            let store = SqliteStore::open(&path).unwrap();
            let mut v = verdict();
            v.at = 90;
            v.body = VerdictBody::Judged {
                kind: Kind::Reference,
                folder: None,
                content_class: "general".into(),
                suggest_delete: false,
                next_step: String::new(),
                deadline: None,
                attachment_unread: false,
            };
            store.put_verdict(&v).unwrap();
            let (from, to, reverses) = if reverse {
                let id = store
                    .begin_move(&key(), INBOX, ARCHIVE, "sync", 95, None, None, None)
                    .unwrap();
                store.finish_move(id, MoveState::Executed).unwrap();
                (ARCHIVE, INBOX, Some(id))
            } else {
                (INBOX, "Work", None)
            };
            let id = {
                let _guard = store.lock().unwrap();
                store
                    .begin_move(&key(), from, to, "cli", 110, reverses, None, None)
                    .unwrap()
            };
            // Publish while the intent is unresolved, including retained, run-start,
            // equal-move and later timestamps. None establishes publication order.
            v.at = published_at;
            v.score = Some(0.1);
            if let VerdictBody::Judged { kind, .. } = &mut v.body {
                *kind = Kind::UserAction;
            }
            store.put_verdict(&v).unwrap();
            store.finish_move(id, MoveState::Executed).unwrap();
            let before = store.recent_corrections(20).unwrap();
            assert_eq!(before.len(), 1);
            assert_eq!(before[0].was, Some(Kind::Reference));
            // Further publications must not rewrite a completed override either.
            v.at = 90;
            store.put_verdict(&v).unwrap();
            drop(store);
            let reopened = SqliteStore::open(&path).unwrap();
            assert_eq!(reopened.recent_corrections(20).unwrap(), before);
        }
    }
}

#[test]
fn verdict_published_after_an_unjudged_move_is_not_an_override() {
    let store = SqliteStore::in_memory().unwrap();
    let id = store
        .begin_move(&key(), INBOX, ARCHIVE, "cli", 110, None, None, None)
        .unwrap();
    let mut v = verdict();
    v.at = 90;
    store.put_verdict(&v).unwrap();
    store.finish_move(id, MoveState::Executed).unwrap();
    assert!(store.recent_corrections(20).unwrap().is_empty());
}

#[test]
fn undo_refuses_an_unrelated_open_intent_without_moving_mail() {
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::new([message(INBOX, false)]);
    let mover = mover(&mail, &store);
    let original = mover
        .move_mail(&key(), INBOX, ARCHIVE, "sync")
        .unwrap()
        .move_id
        .unwrap();
    store
        .begin_move(
            &MailKey("other".into()),
            INBOX,
            ARCHIVE,
            "sync",
            0,
            None,
            None,
            None,
        )
        .unwrap();
    assert!(mover
        .undo(original, "cli")
        .unwrap_err()
        .to_string()
        .contains("pending moves need reconciliation"));
    assert!(mail.find(ARCHIVE, &key()).unwrap().is_some());
    assert!(mail.find(INBOX, &key()).unwrap().is_none());
    assert_eq!(store.get_move(original).unwrap().unwrap().undone_by, None);
    assert_eq!(store.recent_moves(10).unwrap().len(), 2);
}

#[test]
fn every_move_insert_has_atomic_set_membership() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sets.db");
    let store = SqliteStore::open(&path).unwrap();
    let intent = store
        .begin_move(&key(), INBOX, ARCHIVE, "sync", 1, None, None, None)
        .unwrap();
    let rejected = store
        .record_rejected(&key(), INBOX, ARCHIVE, "cli", 2, None, None)
        .unwrap();
    let scoped = store
        .begin_move(
            &MailKey("other@example.test".into()),
            INBOX,
            ARCHIVE,
            "sync",
            3,
            None,
            Some("automatic-set"),
            Some("Automatic sorting"),
        )
        .unwrap();
    let first = store.get_move(intent).unwrap().unwrap().set_id.unwrap();
    let second = store.get_move(rejected).unwrap().unwrap().set_id.unwrap();
    assert_ne!(first, second);
    assert_eq!(
        store.get_move(scoped).unwrap().unwrap().set_id.as_deref(),
        Some("automatic-set")
    );
    assert_eq!(store.changes(None, "owner").unwrap().len(), 3);
    drop(store);
    let db = rusqlite::Connection::open(&path).unwrap();
    let required: i64 = db
        .query_row(
            "SELECT \"notnull\" FROM pragma_table_info('moves') WHERE name='set_id'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(required, 1);
    assert!(db
        .execute("UPDATE moves SET set_id=NULL WHERE id=?", [intent])
        .is_err());
}

#[test]
fn an_earlier_version_one_shape_is_refused_not_misread() {
    use rusqlite::Connection;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old-v1.db");
    {
        // The wave-6a version-1 schema: no global change sequence, no typed state check.
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE moves (id INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL, source TEXT NOT NULL,
             destination TEXT NOT NULL, via TEXT NOT NULL, state TEXT NOT NULL, undone_by INTEGER, at INTEGER NOT NULL,
             reverses INTEGER, verdict_id INTEGER, set_id TEXT NOT NULL, label TEXT);
             CREATE TABLE calendar_changes (id INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT NOT NULL,
             finished INTEGER NOT NULL DEFAULT 0, reverses INTEGER, set_id TEXT, at INTEGER NOT NULL DEFAULT (unixepoch()));
             CREATE TABLE outbox (id TEXT PRIMARY KEY, set_id TEXT NOT NULL, subject TEXT NOT NULL, kind TEXT NOT NULL,
             state TEXT NOT NULL, payload TEXT NOT NULL, backend_id TEXT, token_hash BLOB, expires INTEGER NOT NULL,
             result TEXT, at INTEGER NOT NULL);
             PRAGMA user_version=1;",
        )
        .unwrap();
        db.execute("INSERT INTO moves(key,source,destination,via,state,at,set_id) VALUES ('k','Inbox','Archive','sync','\"Intent\"',1,'s')", [])
            .unwrap();
    }
    for result in [SqliteStore::open(&path), SqliteStore::open_read_only(&path)] {
        let message = result.err().unwrap().0;
        assert!(
            message.contains("recreate the database"),
            "an unordered version-1 database must be refused: {message}"
        );
    }
    // Nothing was written to it.
    let db = Connection::open(&path).unwrap();
    let tables: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name='change_seq'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, 0);
}

#[test]
fn outbox_states_are_stored_only_through_the_typed_transitions() {
    use stagecoach_store::OutboxState;
    let store = SqliteStore::in_memory().unwrap();
    let row = |state: &str| OutboxRecord {
        id: format!("id-{state}"),
        set_id: "set".into(),
        subject: "owner".into(),
        kind: "send".into(),
        state: state.into(),
        payload: "{}".into(),
        backend_id: None,
        token_hash: None,
        expires: 0,
        result: None,
        at: 0,
    };
    // A state the type cannot represent cannot be stored at all.
    assert!(store.insert_outbox(&row("expired")).is_err());
    assert!(store.insert_outbox(&row("nonsense")).is_err());
    store.insert_outbox(&row("pending")).unwrap();
    // Finishing with a state the type cannot parse is refused before any write.
    assert!(store
        .finish_outbox("id-pending", "pending", "expired", None, None)
        .is_err());
    // And a transition the type forbids is refused even with valid states.
    assert!(store
        .finish_outbox("id-pending", "pending", "confirmed", None, None)
        .is_err());
    assert_eq!(
        OutboxState::parse(store.outbox("id-pending").unwrap().unwrap().state.as_str()),
        Some(OutboxState::Pending)
    );
    store
        .finish_outbox("id-pending", "pending", "discarded", None, None)
        .unwrap();
    assert_eq!(
        OutboxState::parse(store.outbox("id-pending").unwrap().unwrap().state.as_str()),
        Some(OutboxState::Discarded)
    );
}
