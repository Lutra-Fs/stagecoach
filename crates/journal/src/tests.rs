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
            .begin_move(
                stagecoach_types::MoveIntent {
                    key: &key(),
                    from: INBOX,
                    to: ARCHIVE,
                    via: "sync",
                    at: 1,
                    set_id: None,
                    label: None,
                },
                None,
            )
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
            .begin_move(
                stagecoach_types::MoveIntent {
                    key: &key(),
                    from: INBOX,
                    to: ARCHIVE,
                    via: "sync",
                    at: 1,
                    set_id: None,
                    label: None,
                },
                None,
            )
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
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &key(),
                from: INBOX,
                to: ARCHIVE,
                via: "sync",
                at: 1,
                set_id: None,
                label: None,
            },
            None,
        )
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
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &key(),
                from: INBOX,
                to: ARCHIVE,
                via: "sync",
                at: 1,
                set_id: None,
                label: None,
            },
            None,
        )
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
fn every_new_move_refuses_an_unrelated_open_intent() {
    for authorized in [false, true] {
        let store = SqliteStore::in_memory().unwrap();
        let mail = FakeMail::new([message(INBOX, false)]);
        store
            .begin_move(
                stagecoach_types::MoveIntent {
                    key: &MailKey("other".into()),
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
            stagecoach_types::MoveIntent {
                key: &MailKey("other".into()),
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
fn batch_verifies_each_intent_and_undoes_executed_members_without_body_reads() {
    let store = SqliteStore::in_memory().unwrap();
    let rows: Vec<_> = (0..6)
        .map(|i| {
            let mut m = message(INBOX, i == 1);
            m.envelope.key = MailKey(format!("batch-{i}"));
            m.envelope.at.id = i.to_string();
            m
        })
        .collect();
    let keys: Vec<_> = rows.iter().map(|m| m.envelope.key.clone()).collect();
    let mut duplicate = rows[2].clone();
    duplicate.envelope.at.folder = ARCHIVE.into();
    let mail = FakeMail::new(rows.into_iter().chain([duplicate]));
    // Two successful moves, then a copy and a refusal. The remaining
    // preflight rejections never leave Inbox.
    let mover = mover(&mail, &store).with_set(Some("batch"), Some("sorting"));
    let first = mover
        .move_batch(&keys[..4], INBOX, ARCHIVE, "sync", |_| Ok(()))
        .unwrap();
    assert_eq!(
        first.iter().map(|r| r.state).collect::<Vec<_>>(),
        [
            MoveState::Executed,
            MoveState::Rejected,
            MoveState::Rejected,
            MoveState::Executed
        ]
    );
    mail.script(MoveFault::Copy);
    mail.script(MoveFault::Refuse);
    let rest = mover
        .move_batch(&keys[4..], INBOX, ARCHIVE, "sync", |_| Ok(()))
        .unwrap();
    assert_eq!(
        [rest[0].state, rest[1].state],
        [MoveState::Unverified, MoveState::Rejected]
    );
    assert!(store.open_intents().unwrap().is_empty());
    for row in store.recent_moves(6).unwrap() {
        assert_eq!(row.set_id.as_deref(), Some("batch"));
        if row.state == MoveState::Executed {
            let undone = mover.undo(row.id, "undo").unwrap();
            assert_eq!(undone.state, MoveState::Executed);
            assert!(store.is_hands_off(&row.key).unwrap());
        }
    }
    assert!(mail.read_calls().is_empty());
}
