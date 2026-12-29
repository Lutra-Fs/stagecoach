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
fn move_and_undo_resolve_a_new_uid_and_only_an_inbox_return_marks_hands_off() {
    // Undoing a move out of Inbox restores the mail and protects it from automation
    // for good; a move between other folders undone is just a move.
    for (from, to, hands_off) in [(INBOX, ARCHIVE, true), (ARCHIVE, "Work", false)] {
        let store = SqliteStore::in_memory().unwrap();
        let mail = FakeMail::new([message(from, false)]);
        let mover = mover(&mail, &store);
        let moved = mover.move_mail(&key(), from, to, "sync").unwrap();
        assert_eq!(moved.state, MoveState::Executed);
        assert!(mail.find(from, &key()).unwrap().is_none());
        assert_ne!(mail.find(to, &key()).unwrap().unwrap().id, "17");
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
        assert!(mail.find(from, &key()).unwrap().is_some());
        assert_eq!(
            store.is_hands_off(&key()).unwrap(),
            hands_off,
            "{from}->{to}"
        );
        // Every undo is single use.
        assert_eq!(
            mover.undo(moved.move_id.unwrap(), "cli").unwrap().state,
            MoveState::Rejected
        );
    }
}
#[test]
fn undo_refuses_spent_failing_or_invalid_records_and_leaves_the_original_unmarked() {
    let store = SqliteStore::in_memory().unwrap();
    let empty = FakeMail::default();
    let idle = mover(&empty, &store);
    assert_eq!(idle.undo(999, "cli").unwrap().state, MoveState::Rejected);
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
        assert_eq!(idle.undo(id, "cli").unwrap().state, MoveState::Rejected);
    }
    assert!(!store.is_hands_off(&key()).unwrap());
    // An undo the backend refuses keeps the original move unmarked and the mail
    // protected, and a later attempt can still succeed.
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::new([message(INBOX, false)]);
    let id = mover(&mail, &store)
        .move_mail(&key(), INBOX, ARCHIVE, "sync")
        .unwrap()
        .move_id
        .unwrap();
    mail.script(MoveFault::Refuse);
    assert_eq!(
        mover(&mail, &store).undo(id, "cli").unwrap().state,
        MoveState::Rejected
    );
    assert_eq!(store.get_move(id).unwrap().unwrap().undone_by, None);
    assert!(store.is_hands_off(&key()).unwrap());
    assert_eq!(
        mover(&mail, &store).undo(id, "cli").unwrap().state,
        MoveState::Executed
    );
}
#[test]
fn preflight_rejections_record_only_a_rejection_and_move_nothing() {
    // (where the mail is, flagged, from, to, outcome). A flagged Inbox mail stays while
    // flagged mail elsewhere moves; a missing source, an unknown or identical folder and
    // a duplicate destination are refused before the backend is asked.
    for (folder, flagged, from, to, expected) in [
        (INBOX, true, INBOX, ARCHIVE, MoveState::Rejected),
        (ARCHIVE, true, ARCHIVE, INBOX, MoveState::Executed),
        (ARCHIVE, false, INBOX, ARCHIVE, MoveState::Rejected),
        (INBOX, false, INBOX, "Typo", MoveState::Rejected),
        (INBOX, false, "Typo", ARCHIVE, MoveState::Rejected),
        (INBOX, false, INBOX, INBOX, MoveState::Rejected),
        (INBOX, false, INBOX, "Work", MoveState::Executed),
    ] {
        let store = SqliteStore::in_memory().unwrap();
        let mail = FakeMail::new([message(folder, flagged)]);
        let moved = mover(&mail, &store)
            .move_mail(&key(), from, to, "cli")
            .unwrap();
        assert_eq!(moved.state, expected, "{folder} {from}->{to}");
        assert_eq!(store.recent_moves(10).unwrap().len(), 1);
        assert_eq!(store.recent_moves(10).unwrap()[0].state, expected);
        assert!(store.open_intents().unwrap().is_empty());
        // A refused mail never leaves its folder; an executed one is at `to`.
        let now_in = if expected == MoveState::Executed {
            to
        } else {
            folder
        };
        assert!(
            mail.find(now_in, &key()).unwrap().is_some(),
            "{folder} {from}->{to}"
        );
    }
    // The same key already in the destination is a duplicate, refused before any move.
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
fn backend_faults_end_in_a_verified_state_or_a_loud_reconcilable_error() {
    // (fault, Ok state or an open intent that reconciles to this state).
    for (fault, verified, open) in [
        (MoveFault::Refuse, Some(MoveState::Rejected), None),
        (MoveFault::Lose, Some(MoveState::Unverified), None),
        (MoveFault::Noop, Some(MoveState::Rejected), None),
        (MoveFault::Copy, Some(MoveState::Unverified), None),
        (MoveFault::ServiceBefore, None, Some(MoveState::Rejected)),
        (MoveFault::ServiceAfter, None, Some(MoveState::Executed)),
    ] {
        let store = SqliteStore::in_memory().unwrap();
        let mail = FakeMail::new([message(INBOX, false)]);
        mail.script(fault);
        let mover = mover(&mail, &store);
        let result = mover.move_mail(&key(), INBOX, ARCHIVE, "sync");
        let state = match (verified, open) {
            (Some(state), _) => {
                assert_eq!(result.unwrap().state, state, "{fault:?}");
                assert!(store.open_intents().unwrap().is_empty(), "{fault:?}");
                state
            }
            (None, Some(state)) => {
                assert!(
                    matches!(result, Err(MoveError::Backend(BackendError::Service(_)))),
                    "{fault:?}"
                );
                assert_eq!(store.open_intents().unwrap().len(), 1, "{fault:?}");
                assert_eq!(mover.reconcile().unwrap()[0].state, state, "{fault:?}");
                state
            }
            _ => unreachable!(),
        };
        assert_eq!(store.recent_moves(1).unwrap()[0].state, state, "{fault:?}");
        assert!(store.open_intents().unwrap().is_empty(), "{fault:?}");
    }
}
#[test]
fn read_failures_never_guess_outcomes_and_keep_the_intent_for_a_later_reconciliation() {
    // Reads fail after 0..3 successful finds: before the intent, around it, or after
    // the backend move. Nothing is guessed; once an intent exists it survives until a
    // reconcile can read both locations.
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
    // A reconcile that cannot read both sides is an error that leaves the intent open.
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
fn every_crash_window_reopens_to_the_truthful_state() {
    // After the intent (backend never ran), after the backend, and before the finish
    // is committed: the reopened store reconciles each to what actually happened.
    crash_and_reopen(Some(MoveFault::CrashBefore), MoveState::Rejected);
    crash_and_reopen(Some(MoveFault::CrashAfter), MoveState::Executed);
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

/// Child half of the two process tests below. `ready` is written once the store is
/// open, `trying` right before the blocking lock call, `acquired` once it returns.
#[test]
fn lock_child_process() {
    let Some(path) = std::env::var_os("STAGECOACH_TEST_LOCK_DB") else {
        return;
    };
    let path = std::path::PathBuf::from(path);
    let store = SqliteStore::open(&path).unwrap();
    std::fs::write(path.with_extension("ready"), b"ready").unwrap();
    std::fs::write(path.with_extension("trying"), b"trying").unwrap();
    let _guard = store.lock().unwrap();
    std::fs::write(path.with_extension("acquired"), b"acquired").unwrap();
    if std::env::var_os("STAGECOACH_TEST_KILL_LOCK_HOLDER").is_some() {
        loop {
            std::thread::park();
        }
    }
}
/// Spawn the lock child on `path` and wait until it has written `marker`.
fn lock_child(path: &std::path::Path, marker: &str, kill_holder: bool) -> std::process::Child {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "tests::lock_child_process", "--nocapture"])
        .env("STAGECOACH_TEST_LOCK_DB", path);
    if kill_holder {
        command.env("STAGECOACH_TEST_KILL_LOCK_HOLDER", "1");
    }
    let mut child = command.spawn().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !path.with_extension(marker).exists() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not write {marker}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child
}
#[test]
fn sqlite_lock_contends_across_processes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("process.db");
    let store = SqliteStore::open(&path).unwrap();
    let guard = store.lock().unwrap();
    let mut child = lock_child(&path, "trying", false);
    // The child is scheduled and at its lock call: while this process holds the lock,
    // nothing it does acquires it.
    let contention = std::time::Instant::now() + Duration::from_millis(300);
    while std::time::Instant::now() < contention {
        assert!(
            !path.with_extension("acquired").exists(),
            "child acquired a lock this process still holds"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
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

fn dated(id: &str, date: &str) -> Message {
    let mut value = message(INBOX, false);
    value.envelope.at.id = id.into();
    value.envelope.date = date.into();
    value
}
#[test]
fn fake_mail_lists_newest_first_by_instant_with_limit_and_folder_filter() {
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
    // Instants order the list across offsets, fractional seconds break ties down to
    // the millisecond, and the id breaks whatever tie remains.
    let offsets = [
        ("older", "2026-11-15T10:00:00+11:00"),
        ("newer", "2026-11-15T00:00:00Z"),
        ("newest", "2026-11-14T20:30:00-04:00"),
    ];
    let mail = FakeMail::new(offsets.iter().map(|(id, date)| dated(id, date)));
    for limit in 0..=3 {
        let ids: Vec<_> = mail
            .list(INBOX, limit)
            .unwrap()
            .into_iter()
            .map(|e| e.at.id)
            .collect();
        assert_eq!(ids, ["newest", "newer", "older"][..limit]);
    }
    let mail = FakeMail::new(offsets[..2].iter().map(|(id, date)| dated(id, date)));
    assert_eq!(mail.list(INBOX, 1).unwrap()[0].at.id, "newer");
    let fractions = [
        ("a", "2026-11-15T11:00:00.1+11:00"),
        ("z", "2026-11-15T00:00:00.100Z"),
        ("b", "2026-11-15T00:00:00.101Z"),
    ];
    let mail = FakeMail::new(fractions.iter().map(|(id, date)| dated(id, date)));
    let listed = mail.list(INBOX, 3).unwrap();
    assert_eq!(
        listed.iter().map(|e| e.at.id.as_str()).collect::<Vec<_>>(),
        vec!["b", "z", "a"]
    );
    assert_eq!(listed[2].date, fractions[0].1);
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
    let mut child = lock_child(&path, "acquired", true);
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
fn fake_mail_rejects_bad_fixture_dates_and_ambiguous_keys() {
    let broken = FakeMail::new([dated("17", "not a date")]);
    let error = broken.list(INBOX, 1).unwrap_err().to_string();
    assert!(error.contains("Inbox:17"));
    assert!(error.contains("RFC 3339 fixture date"));
    assert!(broken.list(ARCHIVE, 1).unwrap().is_empty());
    // An unknown date sorts last and lists; two copies of one key cannot be found.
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
fn every_new_move_or_undo_refuses_an_unrelated_open_intent_without_side_effects() {
    for undo in [false, true] {
        let store = SqliteStore::in_memory().unwrap();
        let mail = FakeMail::new([message(INBOX, false)]);
        let mover = mover(&mail, &store);
        let original = undo.then(|| {
            mover
                .move_mail(&key(), INBOX, ARCHIVE, "sync")
                .unwrap()
                .move_id
                .unwrap()
        });
        let records = usize::from(undo);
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
        // A plain move, an authorized move and an undo all refuse before touching mail
        // and record nothing: only the unrelated intent is in the journal.
        let attempts: &[bool] = if undo { &[false] } else { &[false, true] };
        for authorized in attempts {
            let result = match (undo, authorized) {
                (false, false) => mover.move_mail(&key(), INBOX, ARCHIVE, "cli").map(|_| ()),
                (false, true) => mover
                    .move_authorized::<MoveError>(&key(), INBOX, ARCHIVE, "sync", &mut || {
                        panic!("must refuse before authorizing")
                    })
                    .map(|_| ()),
                _ => mover.undo(original.unwrap(), "cli").map(|_| ()),
            };
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("pending moves need reconciliation"));
            assert_eq!(store.recent_moves(10).unwrap().len(), 1 + records);
        }
        if undo {
            // The undone move stays where it was, unmarked.
            assert!(mail.find(ARCHIVE, &key()).unwrap().is_some());
            assert!(mail.find(INBOX, &key()).unwrap().is_none());
            assert_eq!(
                store
                    .get_move(original.unwrap())
                    .unwrap()
                    .unwrap()
                    .undone_by,
                None
            );
        } else {
            assert!(mail.find(INBOX, &key()).unwrap().is_some());
        }
    }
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

#[test]
fn batch_labeled_preserves_per_item_labels_case_insensitive_inbox_and_exact_reasons() {
    let store = SqliteStore::in_memory().unwrap();
    let mut valid = message("INBOX", false);
    valid.envelope.key = MailKey("valid@fixture".into());
    valid.envelope.at.id = "1".into();
    valid.envelope.subject = "Valid Mail".into();

    let mut flagged = message("INBOX", true);
    flagged.envelope.key = MailKey("flagged@fixture".into());
    flagged.envelope.at.id = "2".into();
    flagged.envelope.subject = "Flagged Mail".into();

    let mut dup_src = message("INBOX", false);
    dup_src.envelope.key = MailKey("dup@fixture".into());
    dup_src.envelope.at.id = "3".into();
    dup_src.envelope.subject = "Duplicate Mail".into();
    let mut dup_dst = dup_src.clone();
    dup_dst.envelope.at.folder = ARCHIVE.into();
    dup_dst.envelope.at.id = "30".into();

    let mut noop = message("INBOX", false);
    noop.envelope.key = MailKey("noop@fixture".into());
    noop.envelope.at.id = "4".into();
    noop.envelope.subject = "Noop Mail".into();

    let mut copy = message("INBOX", false);
    copy.envelope.key = MailKey("copy@fixture".into());
    copy.envelope.at.id = "5".into();
    copy.envelope.subject = "Copy Mail".into();

    let mail = FakeMail::new([valid, flagged, dup_src, dup_dst, noop, copy]);
    let mover =
        Mover::new(&mail, &store, ["INBOX".to_owned()]).with_set(Some("labeled"), Some("fallback"));

    let keys = vec![
        MailKey("valid@fixture".into()),
        MailKey("flagged@fixture".into()),
        MailKey("dup@fixture".into()),
        MailKey("missing@fixture".into()),
    ];
    let batch = mover
        .move_batch_labeled(
            &keys,
            "INBOX",
            ARCHIVE,
            "mcp",
            |e| Some(format!("{} — {} <{}>", e.subject, e.from_name, e.from_addr)),
            |_| Ok(()),
        )
        .unwrap();
    assert_eq!(batch.outcomes[0].state, MoveState::Executed);
    assert_eq!(batch.outcomes[0].reason, None);
    assert_eq!(batch.outcomes[1].state, MoveState::Rejected);
    assert_eq!(
        batch.outcomes[1].reason.as_deref(),
        Some("flagged mail must stay in Inbox")
    );
    assert_eq!(batch.outcomes[2].state, MoveState::Rejected);
    assert_eq!(
        batch.outcomes[2].reason.as_deref(),
        Some("mail key already exists in destination; resolve the duplicate first")
    );
    assert_eq!(batch.outcomes[3].state, MoveState::Rejected);
    assert_eq!(
        batch.outcomes[3].reason.as_deref(),
        Some("mail is absent from the planned source; refresh the plan")
    );
    let source_keys = batch.source_keys.as_ref().unwrap();
    let dest_keys = batch.destination_keys.as_ref().unwrap();
    assert!(!source_keys.contains(&MailKey("valid@fixture".into())));
    assert!(dest_keys.contains(&MailKey("valid@fixture".into())));
    assert!(source_keys.contains(&MailKey("flagged@fixture".into())));

    let rows = store.recent_moves(10).unwrap();
    let label_of = |key: &str| {
        rows.iter()
            .find(|r| r.key.0 == key)
            .and_then(|r| r.label.clone())
    };
    assert_eq!(
        label_of("valid@fixture").as_deref(),
        Some("Valid Mail — Sender <sender@example.com>")
    );
    assert_eq!(
        label_of("flagged@fixture").as_deref(),
        Some("Flagged Mail — Sender <sender@example.com>")
    );
    assert_eq!(
        label_of("dup@fixture").as_deref(),
        Some("Duplicate Mail — Sender <sender@example.com>")
    );
    assert_eq!(label_of("missing@fixture").as_deref(), Some("fallback"));

    // Invalid and identical folders match Mover::move_authorized reasons.
    let invalid = mover
        .move_batch_labeled(
            &[MailKey("flagged@fixture".into())],
            "INBOX",
            "Unconfigured",
            "mcp",
            |_| None,
            |_| Ok(()),
        )
        .unwrap();
    assert_eq!(
        invalid.outcomes[0].reason.as_deref(),
        Some("folder is not allowed; configure it before moving mail")
    );
    assert!(invalid.source_keys.is_none());
    let same = mover
        .move_batch_labeled(
            &[MailKey("flagged@fixture".into())],
            "INBOX",
            "INBOX",
            "mcp",
            |_| None,
            |_| Ok(()),
        )
        .unwrap();
    assert_eq!(
        same.outcomes[0].reason.as_deref(),
        Some("source and destination are the same")
    );
    assert!(same.source_keys.is_none());

    // Post-move Noop and Copy faults preserve exact Mover::execute reason strings.
    mail.script(MoveFault::Noop);
    mail.script(MoveFault::Copy);
    let faults = mover
        .move_batch_labeled(
            &[
                MailKey("noop@fixture".into()),
                MailKey("copy@fixture".into()),
            ],
            "INBOX",
            ARCHIVE,
            "mcp",
            |_| None,
            |_| Ok(()),
        )
        .unwrap();
    assert_eq!(faults.outcomes[0].state, MoveState::Rejected);
    assert_eq!(
        faults.outcomes[0].reason.as_deref(),
        Some("mail remains in source; refresh the plan before retrying")
    );
    assert_eq!(faults.outcomes[1].state, MoveState::Unverified);
    assert_eq!(
        faults.outcomes[1].reason.as_deref(),
        Some("mail is in both folders or neither; inspect the mailbox")
    );
}

struct CountingMail {
    inner: FakeMail,
    list_calls: std::sync::atomic::AtomicUsize,
    find_calls: std::sync::atomic::AtomicUsize,
    move_mail_calls: std::sync::atomic::AtomicUsize,
    move_mails_calls: std::sync::atomic::AtomicUsize,
    move_mails_log: std::sync::Mutex<Vec<(String, Vec<String>, String)>>,
    fail_service_after_batch_move: std::sync::atomic::AtomicBool,
    fail_other_after_first_in_batch: std::sync::atomic::AtomicBool,
}

impl CountingMail {
    fn new(inner: FakeMail) -> Self {
        Self {
            inner,
            list_calls: std::sync::atomic::AtomicUsize::new(0),
            find_calls: std::sync::atomic::AtomicUsize::new(0),
            move_mail_calls: std::sync::atomic::AtomicUsize::new(0),
            move_mails_calls: std::sync::atomic::AtomicUsize::new(0),
            move_mails_log: std::sync::Mutex::new(Vec::new()),
            fail_service_after_batch_move: std::sync::atomic::AtomicBool::new(false),
            fail_other_after_first_in_batch: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn reset_counts(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        self.list_calls.store(0, Relaxed);
        self.find_calls.store(0, Relaxed);
        self.move_mail_calls.store(0, Relaxed);
        self.move_mails_calls.store(0, Relaxed);
        self.move_mails_log.lock().unwrap().clear();
    }

    fn list_calls(&self) -> usize {
        self.list_calls.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn find_calls(&self) -> usize {
        self.find_calls.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn move_mails_calls(&self) -> usize {
        self.move_mails_calls
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn move_mails_log(&self) -> Vec<(String, Vec<String>, String)> {
        self.move_mails_log.lock().unwrap().clone()
    }

    fn set_fail_service_after_batch_move(&self, fail: bool) {
        self.fail_service_after_batch_move
            .store(fail, std::sync::atomic::Ordering::Relaxed);
    }

    fn set_fail_other_after_first_in_batch(&self, fail: bool) {
        self.fail_other_after_first_in_batch
            .store(fail, std::sync::atomic::Ordering::Relaxed);
    }
}

impl MailBackend for CountingMail {
    fn save_draft(&self, mail: &MailComposition) -> Result<SavedDraft, BackendError> {
        self.inner.save_draft(mail)
    }
    fn delete_draft(&self, draft: &SavedDraft) -> Result<(), BackendError> {
        self.inner.delete_draft(draft)
    }
    fn send(&self, mail: &MailComposition) -> Result<(), BackendError> {
        self.inner.send(mail)
    }
    fn list(&self, folder: &str, limit: usize) -> Result<Vec<Envelope>, BackendError> {
        self.list_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.list(folder, limit)
    }
    fn read(&self, at: &Location) -> Result<Message, BackendError> {
        self.inner.read(at)
    }
    fn find(&self, folder: &str, key: &MailKey) -> Result<Option<Location>, BackendError> {
        self.find_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.find(folder, key)
    }
    fn find_envelope(&self, folder: &str, key: &MailKey) -> Result<Option<Envelope>, BackendError> {
        self.find_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.find_envelope(folder, key)
    }
    fn move_mail(&self, at: &Location, to_folder: &str) -> Result<(), BackendError> {
        self.move_mail_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.move_mail(at, to_folder)
    }
    fn move_mails(&self, from: &str, ids: &[String], to: &str) -> Result<(), BackendError> {
        self.move_mails_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.move_mails_log
            .lock()
            .unwrap()
            .push((from.to_string(), ids.to_vec(), to.to_string()));
        if self
            .fail_other_after_first_in_batch
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            if let Some(first) = ids.first() {
                self.inner
                    .move_mails(from, std::slice::from_ref(first), to)?;
            }
            return Err(BackendError::Other("injected partial batch refusal".into()));
        }
        self.inner.move_mails(from, ids, to)?;
        if self
            .fail_service_after_batch_move
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            return Err(BackendError::Service(
                "injected service error after batch move".into(),
            ));
        }
        Ok(())
    }
    fn folders(&self) -> Result<Vec<String>, BackendError> {
        self.inner.folders()
    }
    fn search(
        &self,
        folder: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Envelope>, BackendError> {
        self.inner.search(folder, query, limit)
    }
}

fn numbered_message(folder: &str, idx: usize) -> Message {
    let mut m = message(folder, false);
    m.envelope.key = MailKey(format!("msg-{idx}@example.com"));
    m.envelope.at.id = format!("uid-{idx}");
    m
}

#[test]
fn undo_batch_reverses_twenty_five_moves_in_four_scans_and_one_batch_move() {
    let store = SqliteStore::in_memory().unwrap();
    let messages: Vec<_> = (0..25).map(|i| numbered_message(INBOX, i)).collect();
    let keys: Vec<_> = messages.iter().map(|m| m.envelope.key.clone()).collect();
    let mail = CountingMail::new(FakeMail::new(messages));
    let mover = Mover::new(&mail, &store, ["Work"]).with_set(Some("sync-25"), None);
    let moved = mover
        .move_batch(&keys, INBOX, ARCHIVE, "sync", |_| Ok(()))
        .unwrap();
    let move_ids: Vec<i64> = moved.iter().map(|o| o.move_id.unwrap()).collect();

    mail.reset_counts();
    let undo_mover = Mover::new(&mail, &store, ["Work"]).with_set(Some("undo-25"), None);
    let undone = undo_mover.undo_batch(&move_ids, "cli").unwrap();

    assert_eq!(undone.len(), 25);
    assert!(undone.iter().all(|o| o.state == MoveState::Executed));
    assert!(
        mail.list_calls() <= 4,
        "expected at most 4 list scans, got {}",
        mail.list_calls()
    );
    assert_eq!(mail.find_calls(), 0);
    assert_eq!(mail.move_mails_calls(), 1);
    assert_eq!(mail.inner.list(INBOX, usize::MAX).unwrap().len(), 25);
    assert!(mail.inner.list(ARCHIVE, usize::MAX).unwrap().is_empty());
    for (idx, (&orig_id, outcome)) in move_ids.iter().zip(&undone).enumerate() {
        assert!(store.is_hands_off(&keys[idx]).unwrap());
        assert_eq!(
            store.get_move(orig_id).unwrap().unwrap().undone_by,
            outcome.move_id
        );
    }
}

#[test]
fn reconcile_and_preview_reconcile_batch_scans_across_shared_folders() {
    let store = SqliteStore::in_memory().unwrap();
    let inner = FakeMail::default();
    let mut expected_states = Vec::new();
    for i in 0..25 {
        let key = MailKey(format!("rec-{i}@example.com"));
        let expected = match i % 5 {
            // Absent in source, unique in destination -> Executed
            0 | 1 => {
                let mut m = numbered_message(ARCHIVE, i);
                m.envelope.key = key.clone();
                inner.insert(m);
                MoveState::Executed
            }
            // Unique in source, absent in destination -> Rejected
            2 => {
                let mut m = numbered_message(INBOX, i);
                m.envelope.key = key.clone();
                inner.insert(m);
                MoveState::Rejected
            }
            // Absent in both -> Unverified
            3 => MoveState::Unverified,
            // Present in both (or duplicate in destination) -> Unverified
            _ => {
                let mut m_src = numbered_message(INBOX, i);
                m_src.envelope.key = key.clone();
                inner.insert(m_src);
                let mut m_dst = numbered_message(ARCHIVE, i);
                m_dst.envelope.key = key.clone();
                m_dst.envelope.at.id = format!("dst-{i}");
                inner.insert(m_dst);
                MoveState::Unverified
            }
        };
        store
            .begin_move(
                MoveIntent {
                    key: &key,
                    from: INBOX,
                    to: ARCHIVE,
                    via: "sync",
                    at: i as i64,
                    set_id: Some("open-25"),
                    label: None,
                },
                None,
            )
            .unwrap();
        expected_states.push(expected);
    }

    let mail = CountingMail::new(inner);
    let mover = Mover::new(&mail, &store, ["Work"]);

    let preview = mover.preview_reconcile().unwrap();
    assert_eq!(mail.list_calls(), 2);
    assert_eq!(mail.find_calls(), 0);
    assert_eq!(store.open_intents().unwrap().len(), 25);
    assert_eq!(
        preview.iter().map(|o| o.state).collect::<Vec<_>>(),
        expected_states
    );

    mail.reset_counts();
    let reconciled = mover.reconcile().unwrap();
    assert_eq!(mail.list_calls(), 2);
    assert_eq!(mail.find_calls(), 0);
    assert_eq!(reconciled, preview);
    assert!(store.open_intents().unwrap().is_empty());

    // Idempotent once settled.
    mail.reset_counts();
    assert!(mover.reconcile().unwrap().is_empty());
    assert_eq!(mail.list_calls(), 0);
}

#[test]
fn undo_batch_stops_at_first_preflight_failure_and_persists_hands_off_before_submit() {
    // Part A: partial preflight failure stops at the first missing move and leaves later moves untouched.
    let store = SqliteStore::in_memory().unwrap();
    let messages: Vec<_> = (0..5).map(|i| numbered_message(INBOX, i)).collect();
    let keys: Vec<_> = messages.iter().map(|m| m.envelope.key.clone()).collect();
    let mail = CountingMail::new(FakeMail::new(messages));
    let mover = Mover::new(&mail, &store, ["Work"]).with_set(Some("partial"), None);
    let moved = mover
        .move_batch(&keys, INBOX, ARCHIVE, "sync", |_| Ok(()))
        .unwrap();
    let move_ids: Vec<i64> = moved.iter().map(|o| o.move_id.unwrap()).collect();

    // Remove message #2 from Archive so preflight fails at index 2.
    let missing_loc = mail.inner.find(ARCHIVE, &keys[2]).unwrap().unwrap();
    mail.inner.remove(&missing_loc);

    let outcomes = mover.undo_batch(&move_ids, "cli").unwrap();
    assert_eq!(
        outcomes.iter().map(|o| o.state).collect::<Vec<_>>(),
        vec![
            MoveState::Executed,
            MoveState::Executed,
            MoveState::Rejected
        ]
    );
    for i in 0..2 {
        assert!(mail.inner.find(INBOX, &keys[i]).unwrap().is_some());
        assert!(store.is_hands_off(&keys[i]).unwrap());
        assert!(store
            .get_move(move_ids[i])
            .unwrap()
            .unwrap()
            .undone_by
            .is_some());
    }
    // Move #2 hit a mail preflight rejection while returning to Inbox: still marked hands_off.
    assert!(store.is_hands_off(&keys[2]).unwrap());
    assert_eq!(
        store.get_move(move_ids[2]).unwrap().unwrap().undone_by,
        None
    );
    for i in 3..5 {
        assert!(mail.inner.find(ARCHIVE, &keys[i]).unwrap().is_some());
        assert!(!store.is_hands_off(&keys[i]).unwrap());
        assert_eq!(
            store.get_move(move_ids[i]).unwrap().unwrap().undone_by,
            None
        );
    }
    // Only 5 original moves + 2 executed reversals + 1 rejection for #2 = 8 total rows.
    assert_eq!(store.recent_moves(20).unwrap().len(), 8);

    // Part B: backend refusal during undo_batch still persists hands_off before submission.
    let store = SqliteStore::in_memory().unwrap();
    let messages: Vec<_> = (0..2).map(|i| numbered_message(INBOX, i)).collect();
    let keys: Vec<_> = messages.iter().map(|m| m.envelope.key.clone()).collect();
    let mail = CountingMail::new(FakeMail::new(messages));
    let mover = Mover::new(&mail, &store, ["Work"]);
    let moved = mover
        .move_batch(&keys, INBOX, ARCHIVE, "sync", |_| Ok(()))
        .unwrap();
    let move_ids: Vec<i64> = moved.iter().map(|o| o.move_id.unwrap()).collect();

    mail.inner.script(MoveFault::Refuse);
    let refused = mover.undo_batch(&move_ids, "cli").unwrap();
    assert_eq!(
        refused.iter().map(|o| o.state).collect::<Vec<_>>(),
        vec![MoveState::Rejected, MoveState::Rejected]
    );
    for i in 0..2 {
        assert!(store.is_hands_off(&keys[i]).unwrap());
        assert_eq!(
            store.get_move(move_ids[i]).unwrap().unwrap().undone_by,
            None
        );
    }
    let retried = mover.undo_batch(&move_ids, "cli").unwrap();
    assert_eq!(
        retried.iter().map(|o| o.state).collect::<Vec<_>>(),
        vec![MoveState::Executed, MoveState::Executed]
    );
}

#[test]
fn undo_batch_service_error_leaves_intents_open_and_reconcile_settles_in_one_scan_per_folder() {
    // Part A: service error after the backend moved all 10 messages.
    let store = SqliteStore::in_memory().unwrap();
    let messages: Vec<_> = (0..10).map(|i| numbered_message(INBOX, i)).collect();
    let keys: Vec<_> = messages.iter().map(|m| m.envelope.key.clone()).collect();
    let mail = CountingMail::new(FakeMail::new(messages));
    let mover = Mover::new(&mail, &store, ["Work"]);
    let moved = mover
        .move_batch(&keys, INBOX, ARCHIVE, "sync", |_| Ok(()))
        .unwrap();
    let move_ids: Vec<i64> = moved.iter().map(|o| o.move_id.unwrap()).collect();

    mail.set_fail_service_after_batch_move(true);
    assert!(matches!(
        mover.undo_batch(&move_ids, "cli"),
        Err(MoveError::Backend(BackendError::Service(_)))
    ));
    assert_eq!(store.open_intents().unwrap().len(), 10);
    for key in &keys {
        assert!(store.is_hands_off(key).unwrap());
    }

    mail.reset_counts();
    let settled = mover.reconcile().unwrap();
    assert_eq!(mail.list_calls(), 2);
    assert_eq!(mail.find_calls(), 0);
    assert_eq!(settled.len(), 10);
    assert!(settled.iter().all(|o| o.state == MoveState::Executed));
    assert!(store.open_intents().unwrap().is_empty());
    for (&orig_id, outcome) in move_ids.iter().zip(&settled) {
        assert_eq!(
            store.get_move(orig_id).unwrap().unwrap().undone_by,
            outcome.move_id
        );
    }

    // Part B: service error midway after the first message moves.
    let store = SqliteStore::in_memory().unwrap();
    let messages: Vec<_> = (0..5).map(|i| numbered_message(INBOX, i)).collect();
    let keys: Vec<_> = messages.iter().map(|m| m.envelope.key.clone()).collect();
    let mail = CountingMail::new(FakeMail::new(messages));
    let mover = Mover::new(&mail, &store, ["Work"]);
    let moved = mover
        .move_batch(&keys, INBOX, ARCHIVE, "sync", |_| Ok(()))
        .unwrap();
    let move_ids: Vec<i64> = moved.iter().map(|o| o.move_id.unwrap()).collect();

    mail.inner.script(MoveFault::ServiceAfter);
    assert!(matches!(
        mover.undo_batch(&move_ids, "cli"),
        Err(MoveError::Backend(BackendError::Service(_)))
    ));
    assert_eq!(store.open_intents().unwrap().len(), 5);

    mail.reset_counts();
    let settled = mover.reconcile().unwrap();
    assert_eq!(mail.list_calls(), 2);
    assert_eq!(mail.find_calls(), 0);
    assert_eq!(settled[0].state, MoveState::Executed);
    assert!(settled[1..].iter().all(|o| o.state == MoveState::Rejected));
    assert_eq!(
        store.get_move(move_ids[0]).unwrap().unwrap().undone_by,
        settled[0].move_id
    );
    for &orig_id in &move_ids[1..] {
        assert_eq!(store.get_move(orig_id).unwrap().unwrap().undone_by, None);
    }
}

#[test]
fn undo_batch_preserves_contiguous_pair_order_and_stops_before_next_run_on_failure() {
    // Part A: non-contiguous (from, to) pairs [Archive->Inbox, Work->Inbox, Archive->Inbox]
    // are executed in exact contiguous-run order rather than coalesced across runs.
    let store = SqliteStore::in_memory().unwrap();
    let messages: Vec<_> = (0..3).map(|i| numbered_message(INBOX, i)).collect();
    let keys: Vec<_> = messages.iter().map(|m| m.envelope.key.clone()).collect();
    let mail = CountingMail::new(FakeMail::new(messages));
    let mover = Mover::new(&mail, &store, ["Work"]);
    let m0 = mover
        .move_mail(&keys[0], INBOX, ARCHIVE, "sync")
        .unwrap()
        .move_id
        .unwrap();
    let m1 = mover
        .move_mail(&keys[1], INBOX, "Work", "sync")
        .unwrap()
        .move_id
        .unwrap();
    let m2 = mover
        .move_mail(&keys[2], INBOX, ARCHIVE, "sync")
        .unwrap()
        .move_id
        .unwrap();

    mail.reset_counts();
    let outcomes = mover.undo_batch(&[m0, m1, m2], "cli").unwrap();
    assert_eq!(outcomes.len(), 3);
    assert!(outcomes.iter().all(|o| o.state == MoveState::Executed));
    let log = mail.move_mails_log();
    assert_eq!(log.len(), 3);
    assert_eq!((log[0].0.as_str(), log[0].2.as_str()), (ARCHIVE, INBOX));
    assert_eq!((log[1].0.as_str(), log[1].2.as_str()), ("Work", INBOX));
    assert_eq!((log[2].0.as_str(), log[2].2.as_str()), (ARCHIVE, INBOX));

    // Part B: when an earlier run fails (non-Service refusal), stop before starting the next run.
    let store = SqliteStore::in_memory().unwrap();
    let messages: Vec<_> = (0..2).map(|i| numbered_message(INBOX, i)).collect();
    let keys: Vec<_> = messages.iter().map(|m| m.envelope.key.clone()).collect();
    let mail = CountingMail::new(FakeMail::new(messages));
    let mover = Mover::new(&mail, &store, ["Work"]);
    let m0 = mover
        .move_mail(&keys[0], INBOX, ARCHIVE, "sync")
        .unwrap()
        .move_id
        .unwrap();
    let m1 = mover
        .move_mail(&keys[1], INBOX, "Work", "sync")
        .unwrap()
        .move_id
        .unwrap();

    mail.reset_counts();
    mail.inner.script(MoveFault::Refuse);
    let outcomes = mover.undo_batch(&[m0, m1], "cli").unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].state, MoveState::Rejected);
    assert_eq!(mail.move_mails_calls(), 1);
    assert!(store.is_hands_off(&keys[0]).unwrap());
    // Second run was never started: still in Work, not hands_off, no reverse row recorded.
    assert!(mail.inner.find("Work", &keys[1]).unwrap().is_some());
    assert!(!store.is_hands_off(&keys[1]).unwrap());
    assert_eq!(store.get_move(m1).unwrap().unwrap().undone_by, None);
    // 2 original moves + 1 failed reversal for m0 = 3 total rows.
    assert_eq!(store.recent_moves(10).unwrap().len(), 3);
}

#[test]
fn undo_batch_marks_hands_off_on_preflight_rejection_and_case_insensitive_inbox() {
    let store = SqliteStore::in_memory().unwrap();
    let mut m0 = numbered_message("INBOX", 0);
    m0.envelope.key = MailKey("already-back@example.com".into());
    let mut m1 = numbered_message("INBOX", 1);
    m1.envelope.key = MailKey("upper-inbox@example.com".into());
    let mail = CountingMail::new(FakeMail::new([m0.clone(), m1.clone()]));
    let mover = Mover::new(&mail, &store, ["INBOX"]);

    let move0 = mover
        .move_mail(&m0.envelope.key, "INBOX", ARCHIVE, "sync")
        .unwrap()
        .move_id
        .unwrap();
    let move1 = mover
        .move_mail(&m1.envelope.key, "INBOX", ARCHIVE, "sync")
        .unwrap()
        .move_id
        .unwrap();

    // User already moved m0 back to INBOX manually, so undo preflight rejects it.
    let loc0 = mail.inner.find(ARCHIVE, &m0.envelope.key).unwrap().unwrap();
    mail.inner.move_mail(&loc0, "INBOX").unwrap();

    let res0 = mover.undo_batch(&[move0], "cli").unwrap();
    assert_eq!(res0.len(), 1);
    assert_eq!(res0[0].state, MoveState::Rejected);
    assert!(store.is_hands_off(&m0.envelope.key).unwrap());

    // Valid undo returning to uppercase "INBOX" also marks hands_off.
    let res1 = mover.undo_batch(&[move1], "cli").unwrap();
    assert_eq!(res1.len(), 1);
    assert_eq!(res1[0].state, MoveState::Executed);
    assert_eq!(res1[0].reason, None);
    assert!(store.is_hands_off(&m1.envelope.key).unwrap());

    // Store-invalid undo (already undone) does not mark a rejected original hands_off.
    let rejected_key = MailKey("never-moved@example.com".into());
    let rejected_orig = mover
        .move_mail(&rejected_key, "INBOX", ARCHIVE, "sync")
        .unwrap();
    assert_eq!(rejected_orig.state, MoveState::Rejected);
    let invalid = mover
        .undo_batch(&[rejected_orig.move_id.unwrap()], "cli")
        .unwrap();
    assert_eq!(invalid.len(), 1);
    assert_eq!(invalid[0].state, MoveState::Rejected);
    assert!(!store.is_hands_off(&rejected_key).unwrap());
}

#[test]
fn undo_batch_clears_reason_on_executed_items_during_partial_batch_failure() {
    let store = SqliteStore::in_memory().unwrap();
    let messages: Vec<_> = (0..2).map(|i| numbered_message(INBOX, i)).collect();
    let keys: Vec<_> = messages.iter().map(|m| m.envelope.key.clone()).collect();
    let mail = CountingMail::new(FakeMail::new(messages));
    let mover = Mover::new(&mail, &store, ["Work"]);
    let moved = mover
        .move_batch(&keys, INBOX, ARCHIVE, "sync", |_| Ok(()))
        .unwrap();
    let move_ids: Vec<i64> = moved.iter().map(|o| o.move_id.unwrap()).collect();

    mail.set_fail_other_after_first_in_batch(true);
    let outcomes = mover.undo_batch(&move_ids, "cli").unwrap();
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0].state, MoveState::Executed);
    assert_eq!(outcomes[0].reason, None);
    assert_eq!(outcomes[1].state, MoveState::Rejected);
    assert_eq!(
        outcomes[1].reason.as_deref(),
        Some("injected partial batch refusal")
    );
}

fn wal_commit_count(db_path: &std::path::Path) -> usize {
    let mut wal_os = db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let Ok(bytes) = std::fs::read(wal_os) else {
        return 0;
    };
    if bytes.len() < 32 {
        return 0;
    }
    let page_size = u32::from_be_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if page_size == 0 {
        return 0;
    }
    let header_salt = &bytes[16..24];
    let frame_size = 24 + page_size;
    let mut commits = 0;
    let mut offset = 32;
    while offset + frame_size <= bytes.len() {
        if &bytes[offset + 8..offset + 16] != header_salt {
            break;
        }
        let db_size = u32::from_be_bytes(bytes[offset + 4..offset + 8].try_into().unwrap());
        if db_size != 0 {
            commits += 1;
        }
        offset += frame_size;
    }
    commits
}

#[test]
fn move_batch_labeled_and_undo_batch_use_constant_sqlite_commits() {
    for n in [2usize, 20usize] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("moves_{n}.db"));
        let store = SqliteStore::open(&path).unwrap();
        let messages: Vec<_> = (0..n).map(|i| numbered_message(INBOX, i)).collect();
        let keys: Vec<_> = messages.iter().map(|m| m.envelope.key.clone()).collect();
        let mail = FakeMail::new(messages);
        let mover = Mover::new(&mail, &store, ["Work"]).with_set(Some("batch-set"), None);

        // All-ready batch: exactly 2 WAL commits (1 begin_moves + 1 finish_moves).
        let before = wal_commit_count(&path);
        let batch = mover
            .move_batch_labeled(&keys, INBOX, ARCHIVE, "sync", |_| None, |_| Ok(()))
            .unwrap();
        let move_commits = wal_commit_count(&path) - before;
        assert_eq!(batch.outcomes.len(), n);
        assert!(batch
            .outcomes
            .iter()
            .all(|o| o.state == MoveState::Executed));
        assert_eq!(move_commits, 2, "expected 2 commits for N={n}");

        // Undo batch: constant 3 WAL commits (1 set_hands_off_batch + 1 begin_moves + 1 finish_moves).
        let move_ids: Vec<i64> = batch.outcomes.iter().map(|o| o.move_id.unwrap()).collect();
        let before = wal_commit_count(&path);
        let undone = mover.undo_batch(&move_ids, "cli").unwrap();
        let undo_commits = wal_commit_count(&path) - before;
        assert_eq!(undone.len(), n);
        assert!(undone.iter().all(|o| o.state == MoveState::Executed));
        assert_eq!(undo_commits, 3, "expected 3 commits for undo N={n}");

        // Mixed rejected + ready batch: at most 3 WAL commits (1 rejected + 1 begin + 1 finish).
        let mut mixed_keys = keys.clone();
        mixed_keys.push(MailKey(format!("missing-1-{n}@example.com")));
        mixed_keys.push(MailKey(format!("missing-2-{n}@example.com")));
        let before = wal_commit_count(&path);
        let mixed = mover
            .move_batch_labeled(&mixed_keys, INBOX, ARCHIVE, "sync", |_| None, |_| Ok(()))
            .unwrap();
        let mixed_commits = wal_commit_count(&path) - before;
        assert_eq!(mixed.outcomes.len(), n + 2);
        assert_eq!(mixed_commits, 3, "expected 3 commits for mixed N={n}");
    }
}

#[test]
fn flagged_inbox_mail_moves_only_for_a_mover_an_explicit_request_allowed_it() {
    // Forward moves, one at a time and in a batch: the default refuses and says why;
    // a mover a person's request turned on takes the mail.
    for batch in [false, true] {
        let store = SqliteStore::in_memory().unwrap();
        let mail = FakeMail::new([message(INBOX, true)]);
        let strict = mover(&mail, &store);
        let explicit = mover(&mail, &store).allow_flagged(true);
        let (refused, moved) = if batch {
            (
                strict
                    .move_batch(&[key()], INBOX, ARCHIVE, "sync", |_| Ok(()))
                    .unwrap()
                    .remove(0),
                explicit
                    .move_batch(&[key()], INBOX, ARCHIVE, "mcp", |_| Ok(()))
                    .unwrap()
                    .remove(0),
            )
        } else {
            (
                strict.move_mail(&key(), INBOX, ARCHIVE, "sync").unwrap(),
                explicit.move_mail(&key(), INBOX, ARCHIVE, "mcp").unwrap(),
            )
        };
        assert_eq!(refused.state, MoveState::Rejected, "batch={batch}");
        assert_eq!(refused.reason.as_deref(), Some(crate::mover::FLAGGED));
        assert_eq!(moved.state, MoveState::Executed, "batch={batch}");
        assert!(mail.find(ARCHIVE, &key()).unwrap().is_some());
    }
    // Undo: the person moved unflagged mail from Archive to Inbox and flagged it there.
    // Returning it is a human move too: only an explicit mover makes it.
    for batch in [false, true] {
        let store = SqliteStore::in_memory().unwrap();
        let mail = FakeMail::new([message(ARCHIVE, false)]);
        let id = mover(&mail, &store)
            .move_mail(&key(), ARCHIVE, INBOX, "mcp")
            .unwrap()
            .move_id
            .unwrap();
        let mut flagged = message(INBOX, true);
        flagged.envelope.at = mail.find(INBOX, &key()).unwrap().unwrap();
        mail.remove(&flagged.envelope.at);
        mail.insert(flagged.clone());
        let strict = mover(&mail, &store);
        let explicit = mover(&mail, &store).allow_flagged(true);
        let refused = if batch {
            strict.undo_batch(&[id], "mcp").unwrap().remove(0)
        } else {
            strict.undo(id, "mcp").unwrap()
        };
        assert_eq!(refused.state, MoveState::Rejected, "batch={batch}");
        assert_eq!(refused.reason.as_deref(), Some(crate::mover::FLAGGED));
        assert!(mail.find(INBOX, &key()).unwrap().is_some());
        let done = if batch {
            explicit.undo_batch(&[id], "mcp").unwrap().remove(0)
        } else {
            explicit.undo(id, "mcp").unwrap()
        };
        assert_eq!(done.state, MoveState::Executed, "batch={batch}");
        assert!(mail.find(ARCHIVE, &key()).unwrap().is_some());
        assert!(!store.is_hands_off(&key()).unwrap());
    }
}

#[test]
fn explicit_moves_reach_real_folders_and_undo_never_needs_the_allowlist() {
    let store = SqliteStore::in_memory().unwrap();
    let mail = FakeMail::new([message(INBOX, false)]);
    // Automation's allowlist stays strict: Projects is not configured.
    let refused = mover(&mail, &store)
        .move_mail(&key(), INBOX, "Projects", "sync")
        .unwrap();
    assert_eq!(refused.state, MoveState::Rejected);
    assert_eq!(refused.reason.as_deref(), Some(crate::mover::NOT_ALLOWED));
    let refused = mover(&mail, &store)
        .move_batch(&[key()], INBOX, "Projects", "sync", |_| Ok(()))
        .unwrap();
    assert_eq!(
        refused[0].reason.as_deref(),
        Some(crate::mover::NOT_ALLOWED)
    );
    assert!(mail.find(INBOX, &key()).unwrap().is_some());
    // A mover told the folder is real moves there, from Inbox and on later.
    let moved = mover(&mail, &store)
        .also_allow(["Projects"])
        .move_mail(&key(), INBOX, "Projects", "mcp")
        .unwrap();
    assert_eq!(moved.state, MoveState::Executed);
    let on = mover(&mail, &store)
        .also_allow(["Projects", "Clients"])
        .move_batch(&[key()], "Projects", "Clients", "mcp", |_| Ok(()))
        .unwrap();
    assert_eq!(on[0].state, MoveState::Executed);
    // The default mover reverses both: an executed move's folders were real when it ran,
    // and the mail goes back where it came from.
    let undone = mover(&mail, &store)
        .undo(on[0].move_id.unwrap(), "mcp")
        .unwrap();
    assert_eq!(undone.state, MoveState::Executed);
    let undone = mover(&mail, &store)
        .undo_batch(&[moved.move_id.unwrap()], "mcp")
        .unwrap()
        .remove(0);
    assert_eq!(undone.state, MoveState::Executed);
    assert!(mail.find(INBOX, &key()).unwrap().is_some());
    assert!(store.is_hands_off(&key()).unwrap());
}

#[test]
fn resilient_undo_batch_reverses_every_independent_move_and_journals_each_refusal() {
    // Part A: six moves, one drifted out of Archive and a backend refusal after the first
    // move of the single run. Every move gets its own outcome, in request order.
    let store = SqliteStore::in_memory().unwrap();
    let messages: Vec<_> = (0..6).map(|i| numbered_message(INBOX, i)).collect();
    let keys: Vec<_> = messages.iter().map(|m| m.envelope.key.clone()).collect();
    let mail = CountingMail::new(FakeMail::new(messages));
    let mover = Mover::new(&mail, &store, ["Work"]).with_set(Some("drift"), None);
    let ids: Vec<i64> = mover
        .move_batch(&keys, INBOX, ARCHIVE, "sync", |_| Ok(()))
        .unwrap()
        .into_iter()
        .map(|o| o.move_id.unwrap())
        .collect();
    let drifted = mail.inner.find(ARCHIVE, &keys[2]).unwrap().unwrap();
    mail.inner.remove(&drifted);
    mail.set_fail_other_after_first_in_batch(true);
    let outcomes = Mover::new(&mail, &store, ["Work"])
        .resilient_undo(true)
        .with_set(Some("undo"), None)
        .undo_batch(&ids, "mcp")
        .unwrap();
    assert_eq!(
        outcomes.iter().map(|o| o.state).collect::<Vec<_>>(),
        [
            MoveState::Executed,
            MoveState::Rejected,
            MoveState::Rejected,
            MoveState::Rejected,
            MoveState::Rejected,
            MoveState::Rejected
        ]
    );
    assert_eq!(
        outcomes[2].reason.as_deref(),
        Some("mail is absent from the planned source; refresh the plan")
    );
    assert_eq!(
        outcomes[3].reason.as_deref(),
        Some("injected partial batch refusal")
    );
    assert!(outcomes.iter().all(|o| o.move_id.is_some()));
    // Every mail that was to return to Inbox is protected, refused or not.
    for key in &keys {
        assert!(store.is_hands_off(key).unwrap(), "{}", key.0);
    }
    assert!(mail.inner.find(INBOX, &keys[0]).unwrap().is_some());
    for key in keys[1..5].iter().filter(|key| **key != keys[2]) {
        assert!(
            mail.inner.find(ARCHIVE, key).unwrap().is_some(),
            "{}",
            key.0
        );
    }
    assert!(store.open_intents().unwrap().is_empty());
    // Six originals, one executed reversal and five refused reversal rows.
    assert_eq!(store.recent_moves(20).unwrap().len(), 12);
    assert_eq!(
        store.get_move(ids[0]).unwrap().unwrap().undone_by,
        outcomes[0].move_id
    );
    assert_eq!(store.get_move(ids[1]).unwrap().unwrap().undone_by, None);

    // Part B: a refused run no longer stops the runs after it.
    let store = SqliteStore::in_memory().unwrap();
    let messages: Vec<_> = (0..3).map(|i| numbered_message(INBOX, i)).collect();
    let keys: Vec<_> = messages.iter().map(|m| m.envelope.key.clone()).collect();
    let mail = CountingMail::new(FakeMail::new(messages));
    let mover = Mover::new(&mail, &store, ["Work"]);
    let ids = [
        mover
            .move_mail(&keys[0], INBOX, ARCHIVE, "sync")
            .unwrap()
            .move_id
            .unwrap(),
        mover
            .move_mail(&keys[1], INBOX, "Work", "sync")
            .unwrap()
            .move_id
            .unwrap(),
        mover
            .move_mail(&keys[2], INBOX, ARCHIVE, "sync")
            .unwrap()
            .move_id
            .unwrap(),
    ];
    mail.inner.script(MoveFault::Refuse);
    mail.reset_counts();
    let resilient = Mover::new(&mail, &store, ["Work"]).resilient_undo(true);
    let outcomes = resilient.undo_batch(&ids, "mcp").unwrap();
    assert_eq!(
        outcomes.iter().map(|o| o.state).collect::<Vec<_>>(),
        [
            MoveState::Rejected,
            MoveState::Executed,
            MoveState::Executed
        ]
    );
    assert_eq!(mail.move_mails_calls(), 3);
    assert!(store.is_hands_off(&keys[0]).unwrap());
    assert!(mail.inner.find(ARCHIVE, &keys[0]).unwrap().is_some());
    assert!(mail.inner.find(INBOX, &keys[1]).unwrap().is_some());
    assert!(mail.inner.find(INBOX, &keys[2]).unwrap().is_some());
    assert!(store.open_intents().unwrap().is_empty());

    // Part C: a missing or already reversed move is reported in its place; the rest go on.
    // The refused first move now succeeds on retry, exactly as a person retrying would expect.
    let outcomes = resilient.undo_batch(&[ids[0], 999, ids[1]], "mcp").unwrap();
    assert_eq!(
        outcomes.iter().map(|o| o.state).collect::<Vec<_>>(),
        [
            MoveState::Executed,
            MoveState::Rejected,
            MoveState::Rejected
        ]
    );
    assert_eq!(outcomes[1].move_id, None);
    assert_eq!(
        outcomes[1].reason.as_deref(),
        Some("move 999 does not exist")
    );
    assert_eq!(
        outcomes[2].reason.as_deref(),
        Some("only an executed move that has not been undone can be undone")
    );
    assert!(mail.inner.find(INBOX, &keys[0]).unwrap().is_some());
    // Three originals, one refused and one executed reversal for the first mail, two
    // executed reversals, and one refused row for the already reversed second mail.
    assert_eq!(store.recent_moves(20).unwrap().len(), 8);
    // The stopping default keeps its contract on the same input: it stops at the first
    // move it cannot reverse and touches nothing after it.
    let outcomes = mover.undo_batch(&[ids[1], 999], "cli").unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].state, MoveState::Rejected);
}
