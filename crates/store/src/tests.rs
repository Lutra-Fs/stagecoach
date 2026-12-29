use crate::SqliteStore;
use stagecoach_types::*;
use std::{
    sync::{mpsc, Arc},
    time::Duration,
};

fn key() -> MailKey {
    MailKey("test@example.com".into())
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
        events: vec![],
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
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &key(),
                from: INBOX,
                to: ARCHIVE,
                via: "sync",
                at: 10,
                set_id: None,
                label: None,
            },
            None,
        )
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
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &key(),
                from: ARCHIVE,
                to: INBOX,
                via: "cli",
                at: 11,
                set_id: None,
                label: None,
            },
            Some(first),
        )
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
fn store_contract_holds_in_memory_and_on_disk_and_survives_reopen() {
    store_contract(&SqliteStore::in_memory().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    store_contract(&SqliteStore::open(&path).unwrap());
    // Reopening the file sees the same contract's final state, durably.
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
        2
    );
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM verdicts", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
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
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &key(),
                from: INBOX,
                to: ARCHIVE,
                via: "test",
                at: 1,
                set_id: None,
                label: None,
            },
            None,
        )
        .unwrap();
    drop(guard);
    acquired_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    thread.join().unwrap();
}

#[test]
fn operation_lock_contends_across_threads_and_file_connections() {
    // One in-memory store shared by two threads; two connections to one file.
    let store = Arc::new(SqliteStore::in_memory().unwrap());
    thread_contention(store.clone(), store);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock.db");
    thread_contention(
        Arc::new(SqliteStore::open(&path).unwrap()),
        Arc::new(SqliteStore::open(&path).unwrap()),
    );
}

#[test]
fn read_only_cannot_change_source_state_or_create_missing_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("snapshot.db");
    drop(SqliteStore::open_read_only(&path).unwrap());
    assert!(!path.exists());
    let key = key();
    let store = SqliteStore::open(&path).unwrap();
    let id = store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &key,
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
fn store_validates_reverse_identity_and_blocks_pending_duplicates() {
    let store = SqliteStore::in_memory().unwrap();
    let original = store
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
    assert!(store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &key(),
                from: ARCHIVE,
                to: INBOX,
                via: "cli",
                at: 2,
                set_id: None,
                label: None
            },
            Some(original)
        )
        .is_err());
    store.finish_move(original, MoveState::Executed).unwrap();
    for (k, from, to, id) in [
        (MailKey("other".into()), ARCHIVE, INBOX, original),
        (key(), INBOX, ARCHIVE, original),
        (key(), ARCHIVE, INBOX, 999),
    ] {
        assert!(store
            .begin_move(
                stagecoach_types::MoveIntent {
                    key: &k,
                    from,
                    to,
                    via: "cli",
                    at: 2,
                    set_id: None,
                    label: None
                },
                Some(id)
            )
            .is_err());
    }
    let reverse = store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &key(),
                from: ARCHIVE,
                to: INBOX,
                via: "cli",
                at: 2,
                set_id: None,
                label: None,
            },
            Some(original),
        )
        .unwrap();
    assert!(store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &key(),
                from: ARCHIVE,
                to: INBOX,
                via: "cli",
                at: 3,
                set_id: None,
                label: None
            },
            Some(original)
        )
        .is_err());
    store.finish_move(reverse, MoveState::Rejected).unwrap();
    let retry = store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &key(),
                from: ARCHIVE,
                to: INBOX,
                via: "cli",
                at: 4,
                set_id: None,
                label: None,
            },
            Some(original),
        )
        .unwrap();
    store.finish_move(retry, MoveState::Executed).unwrap();
    assert!(store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &key(),
                from: ARCHIVE,
                to: INBOX,
                via: "cli",
                at: 5,
                set_id: None,
                label: None
            },
            Some(original)
        )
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
        events: vec![],
        attachment_unread: false,
    };
    store.put_verdict(&v).unwrap();
    let automatic = store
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
    store.finish_move(automatic, MoveState::Executed).unwrap();
    assert!(store.recent_corrections(20).unwrap().is_empty());
    let reverse = store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &key(),
                from: ARCHIVE,
                to: INBOX,
                via: "cli",
                at: 2,
                set_id: None,
                label: None,
            },
            Some(automatic),
        )
        .unwrap();
    assert!(store.recent_corrections(20).unwrap().is_empty());
    store.finish_move(reverse, MoveState::Executed).unwrap();
    let manual = store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &key(),
                from: INBOX,
                to: "Work",
                via: "mcp",
                at: 3,
                set_id: None,
                label: None,
            },
            None,
        )
        .unwrap();
    store.finish_move(manual, MoveState::Executed).unwrap();
    for state in [MoveState::Rejected, MoveState::Unverified] {
        let id = store
            .begin_move(
                stagecoach_types::MoveIntent {
                    key: &key(),
                    from: INBOX,
                    to: ARCHIVE,
                    via: "cli",
                    at: 4,
                    set_id: None,
                    label: None,
                },
                None,
            )
            .unwrap();
        store.finish_move(id, state).unwrap();
    }
    let id = store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &MailKey("no-verdict".into()),
                from: INBOX,
                to: ARCHIVE,
                via: "cli",
                at: 5,
                set_id: None,
                label: None,
            },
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
    // Verdicts are disposable; recorded owner corrections retain their own evidence.
    store
        .db()
        .unwrap()
        .execute("DELETE FROM verdicts", [])
        .unwrap();
    assert!(store.verdict(&key()).unwrap().is_none());
    assert_eq!(store.recent_corrections(20).unwrap(), examples);
}

#[test]
fn unsupported_versions_refuse_read_and_write_without_migration() {
    // Every historical shape: the version pragma, the tables it carries, the guidance in
    // the refusal, and the rows that must still read back untouched afterwards. Both open
    // paths refuse; nothing is migrated, created or rewritten.
    const OLD_STATE: &str =
        "CREATE TABLE old_state(value TEXT); INSERT INTO old_state VALUES ('keep');";
    const VERSION_TABLE: &str =
        "CREATE TABLE schema_version(version INTEGER); INSERT INTO schema_version VALUES(4);";
    const EVIDENCE: &str =
        "CREATE TABLE evidence(value TEXT); INSERT INTO evidence VALUES('preserve');";
    // The wave-6a version-1 schema: no global change sequence, no typed state check.
    const WAVE_6A_V1: &str = "CREATE TABLE moves (id INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL, source TEXT NOT NULL,
             destination TEXT NOT NULL, via TEXT NOT NULL, state TEXT NOT NULL, undone_by INTEGER, at INTEGER NOT NULL,
             reverses INTEGER, verdict_id INTEGER, set_id TEXT NOT NULL, label TEXT);
             CREATE TABLE calendar_changes (id INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT NOT NULL,
             finished INTEGER NOT NULL DEFAULT 0, reverses INTEGER, set_id TEXT, at INTEGER NOT NULL DEFAULT (unixepoch()));
             CREATE TABLE outbox (id TEXT PRIMARY KEY, set_id TEXT NOT NULL, subject TEXT NOT NULL, kind TEXT NOT NULL,
             state TEXT NOT NULL, payload TEXT NOT NULL, backend_id TEXT, token_hash BLOB, expires INTEGER NOT NULL,
             result TEXT, at INTEGER NOT NULL);
             INSERT INTO moves(key,source,destination,via,state,at,set_id) VALUES ('k','Inbox','Archive','sync','\"Intent\"',1,'s');";
    const PRESERVE: &str = "preserve the database";
    // (version, setup SQL, guidance, queries proving the file is untouched).
    type Shape<'a> = (i64, &'a str, &'a str, Vec<(&'a str, i64)>);
    let mut shapes: Vec<Shape<'_>> = vec![
        (6, "", PRESERVE, vec![]),
        (
            1,
            WAVE_6A_V1,
            "c4ce770",
            vec![(
                "SELECT COUNT(*) FROM sqlite_master WHERE name='change_seq'",
                0,
            )],
        ),
        (
            1,
            EVIDENCE,
            "c4ce770",
            vec![("SELECT value = 'preserve' FROM evidence", 1)],
        ),
    ];
    for version in [0, 3, 4, 5, 99] {
        shapes.push((
            version,
            OLD_STATE,
            PRESERVE,
            vec![("SELECT value = 'keep' FROM old_state", 1)],
        ));
    }
    // Old version 1 beside the version table must not be mistaken for the new squashed version 1.
    for version in [0, 1] {
        shapes.push((
            version,
            VERSION_TABLE,
            PRESERVE,
            vec![
                ("SELECT version FROM schema_version", 4),
                ("SELECT COUNT(*) FROM sqlite_master WHERE name='moves'", 0),
            ],
        ));
    }
    for (version, setup, guidance, intact) in shapes {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        if !setup.is_empty() {
            db.execute_batch(setup).unwrap();
        }
        db.pragma_update(None, "user_version", version).unwrap();
        for result in [SqliteStore::open(&path), SqliteStore::open_read_only(&path)] {
            let message = result.err().unwrap().0;
            assert!(message.contains(guidance), "version {version}: {message}");
        }
        assert_eq!(
            db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            version
        );
        for (query, expected) in intact {
            assert_eq!(
                db.query_row(query, [], |r| r.get::<_, i64>(0)).unwrap(),
                expected,
                "version {version}: {query}"
            );
        }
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
                events: vec![],
                attachment_unread: false,
            };
            store.put_verdict(&v).unwrap();
            let (from, to, reverses) = if reverse {
                let id = store
                    .begin_move(
                        stagecoach_types::MoveIntent {
                            key: &key(),
                            from: INBOX,
                            to: ARCHIVE,
                            via: "sync",
                            at: 95,
                            set_id: None,
                            label: None,
                        },
                        None,
                    )
                    .unwrap();
                store.finish_move(id, MoveState::Executed).unwrap();
                (ARCHIVE, INBOX, Some(id))
            } else {
                (INBOX, "Work", None)
            };
            let id = {
                let _guard = store.lock().unwrap();
                store
                    .begin_move(
                        stagecoach_types::MoveIntent {
                            key: &key(),
                            from,
                            to,
                            via: "cli",
                            at: 110,
                            set_id: None,
                            label: None,
                        },
                        reverses,
                    )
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
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &key(),
                from: INBOX,
                to: ARCHIVE,
                via: "cli",
                at: 110,
                set_id: None,
                label: None,
            },
            None,
        )
        .unwrap();
    let mut v = verdict();
    v.at = 90;
    store.put_verdict(&v).unwrap();
    store.finish_move(id, MoveState::Executed).unwrap();
    assert!(store.recent_corrections(20).unwrap().is_empty());
}

#[test]
fn every_move_insert_has_atomic_set_membership() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sets.db");
    let store = SqliteStore::open(&path).unwrap();
    let intent = store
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
    let rejected = store
        .record_rejected(stagecoach_types::MoveIntent {
            key: &key(),
            from: INBOX,
            to: ARCHIVE,
            via: "cli",
            at: 2,
            set_id: None,
            label: None,
        })
        .unwrap();
    let scoped = store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &MailKey("other@example.test".into()),
                from: INBOX,
                to: ARCHIVE,
                via: "sync",
                at: 3,
                set_id: Some("automatic-set"),
                label: Some("Automatic sorting"),
            },
            None,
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
fn outbox_states_are_stored_only_through_the_typed_transitions() {
    let store = SqliteStore::in_memory().unwrap();
    let row = |state: OutboxState| OutboxRecord {
        id: format!("id-{}", state.as_str()),
        set_id: "set".into(),
        subject: "owner".into(),
        kind: stagecoach_types::OutboxKind::Send,
        state,
        payload: "{}".into(),
        backend_id: None,
        token_hash: None,
        expires: 0,
        result: None,
        at: 0,
    };
    store.insert_outbox(&row(OutboxState::Pending)).unwrap();
    // Simulate corruption outside normal CHECK-protected writes.
    store
        .db()
        .unwrap()
        .execute_batch("PRAGMA ignore_check_constraints = ON")
        .unwrap();
    // Invalid persisted values must fail at the read boundary, never become defaults.
    for bad in ["expired", "nonsense"] {
        store
            .db()
            .unwrap()
            .execute("UPDATE outbox SET state=?", [bad])
            .unwrap();
        assert!(store.outbox("id-pending").is_err());
    }
    store
        .db()
        .unwrap()
        .execute("UPDATE outbox SET state='pending'", [])
        .unwrap();
    // And a transition the type forbids is refused even with valid states.
    assert!(store
        .finish_outbox(
            "id-pending",
            stagecoach_types::OutboxState::Pending,
            stagecoach_types::OutboxState::Confirmed,
            None,
            None
        )
        .is_err());
    assert_eq!(
        OutboxState::parse(store.outbox("id-pending").unwrap().unwrap().state.as_str()),
        Some(OutboxState::Pending)
    );
    store
        .finish_outbox(
            "id-pending",
            stagecoach_types::OutboxState::Pending,
            stagecoach_types::OutboxState::Discarded,
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        OutboxState::parse(store.outbox("id-pending").unwrap().unwrap().state.as_str()),
        Some(OutboxState::Discarded)
    );
}

#[test]
fn connection_uses_required_durability_and_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(dir.path().join("settings.db")).unwrap();
    let db = store.db().unwrap();
    assert_eq!(
        db.pragma_query_value(None, "busy_timeout", |r| r.get::<_, i64>(0))
            .unwrap(),
        5000
    );
    assert_eq!(
        db.pragma_query_value(None, "synchronous", |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
    assert_eq!(
        db.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
}

#[test]
fn set_closures_preserve_pending_tokens_and_subject_boundaries() {
    let copy = SqliteStore::in_memory().unwrap();
    let pending = OutboxRecord {
        id: "pending".into(),
        set_id: "closed".into(),
        subject: "owner".into(),
        kind: stagecoach_types::OutboxKind::Send,
        state: stagecoach_types::OutboxState::Pending,
        payload: "private draft".into(),
        token_hash: Some(vec![3]),
        backend_id: None,
        result: None,
        at: 0,
        expires: 7,
    };
    copy.insert_outbox(&pending).unwrap();
    copy.close_set("closed", "owner", 2).unwrap();
    assert!(copy.set_is_closed("closed").unwrap());
    assert!(!copy
        .claim_outbox(
            "pending",
            "owner",
            &[3],
            3,
            stagecoach_types::OutboxState::Sending
        )
        .unwrap());
    assert!(!copy
        .claim_outbox(
            "pending",
            "other",
            &[3],
            3,
            stagecoach_types::OutboxState::Discarded
        )
        .unwrap());
    assert!(copy
        .claim_outbox(
            "pending",
            "owner",
            &[3],
            3,
            stagecoach_types::OutboxState::Discarded
        )
        .unwrap());
    // Closure is idempotent for the owner. An existing seal never authorizes a
    // partial snapshot for a different subject, even once the item is discarded.
    {
        let db = &copy;
        for (kind, state) in [
            ("send", "sending"),
            ("send", "confirmed"),
            ("send", "unverified"),
            ("send", "rejected"),
            ("send", "discarded"),
            ("draft", "saving"),
            ("draft", "saved"),
            ("draft", "deleting"),
            ("draft", "deleted"),
        ] {
            db.insert_outbox(&OutboxRecord {
                id: state.into(),
                set_id: state.into(),
                kind: stagecoach_types::OutboxKind::parse(kind).unwrap(),
                state: OutboxState::parse(state).unwrap(),
                ..pending.clone()
            })
            .unwrap();
            assert!(db.close_set(state, "other", 3).is_err(), "{state}");
            assert!(!db.set_is_closed(state).unwrap());
            db.close_set(state, "owner", 4).unwrap();
            assert!(db.close_set(state, "other", 5).is_err(), "{state}");
        }
    }
    copy.close_set("next", "owner", 5).unwrap();
    copy.close_set("next", "owner", 6).unwrap();
    let db = copy.db().unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM outbox WHERE kind='set'", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.query_row(
            "SELECT closed_at FROM closed_sets WHERE set_id='next'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        5
    );
}

#[test]
fn v2_sent_header_cache_is_bounded_and_separate_from_reply_receipts() {
    let copy = SqliteStore::in_memory().unwrap();
    let mut header:Message=serde_json::from_value(serde_json::json!({
        "envelope":{"key":"old","at":{"id":"1","folder":"Sent"},"from_name":"Owner","from_addr":"owner@example.test",
        "subject":"Reply","date":"2026-02-01","seen":true,"flagged":false,"has_attachment":false},
        "body_text":"private body","attachments":[],"references":["thread"]})).unwrap();
    copy.db()
        .unwrap()
        .execute(
            "INSERT INTO matter_sent_receipts(uid,mail_key) VALUES('uid','old')",
            [],
        )
        .unwrap();
    assert!(copy.cache_sent_header(&header).is_err());
    header.body_text.clear();
    copy.cache_sent_header(&header).unwrap();
    assert_eq!(
        copy.sent_header(&header.envelope.key).unwrap(),
        Some(header.clone())
    );
    for i in 0..SENT_PAGE_SIZE * 2 {
        header.envelope.key = MailKey(i.to_string());
        copy.cache_sent_header(&header).unwrap();
    }
    assert_eq!(
        copy.sent_header(&header.envelope.key).unwrap(),
        Some(header)
    );
    assert!(copy.sent_header(&MailKey("old".into())).unwrap().is_none());
    assert!(copy
        .has_sent_receipt("uid", &MailKey("old".into()))
        .unwrap());
}

#[test]
fn sent_header_batch_caches_atomically_and_enforces_capacity() {
    let store = SqliteStore::in_memory().unwrap();
    store.cache_sent_headers(&[]).unwrap();
    let count = |s: &SqliteStore| {
        s.db()
            .unwrap()
            .query_row("SELECT count(*) FROM sent_headers", [], |r| {
                r.get::<_, usize>(0)
            })
            .unwrap()
    };
    assert_eq!(count(&store), 0);

    let make_header = |key: &str| -> Message {
        serde_json::from_value(serde_json::json!({
            "envelope":{"key":key,"at":{"id":key,"folder":"Sent"},"from_name":"Owner","from_addr":"owner@example.test",
            "subject":"Reply","date":"2026-02-01","seen":true,"flagged":false,"has_attachment":false},
            "body_text":"","attachments":[],"references":["thread"]
        }))
        .unwrap()
    };

    // Reject entire batch before writing if any header has non-empty body_text.
    let valid = make_header("valid-before-body");
    let mut with_body = make_header("has-body");
    with_body.body_text = "private".into();
    assert!(store
        .cache_sent_headers(&[valid.clone(), with_body])
        .is_err());
    assert!(store.sent_header(&valid.envelope.key).unwrap().is_none());
    assert_eq!(count(&store), 0);

    // Reject entire batch before writing if any header has non-empty attachments.
    let mut with_attachment = make_header("has-attachment");
    with_attachment.attachments.push(Attachment {
        filename: "doc.pdf".into(),
        content_type: "application/pdf".into(),
        text: None,
    });
    assert!(store
        .cache_sent_headers(&[valid.clone(), with_attachment])
        .is_err());
    assert!(store.sent_header(&valid.envelope.key).unwrap().is_none());
    assert_eq!(count(&store), 0);

    // Batch larger than CAPACITY retains the newest CAPACITY rows in slice order
    // and leaves matter_sent_receipts untouched.
    store
        .db()
        .unwrap()
        .execute(
            "INSERT INTO matter_sent_receipts(uid,mail_key) VALUES('uid','0')",
            [],
        )
        .unwrap();
    let capacity = SENT_PAGE_SIZE * 2;
    let total = capacity + 10;
    let batch: Vec<Message> = (0..total).map(|i| make_header(&i.to_string())).collect();
    store.cache_sent_headers(&batch).unwrap();
    assert_eq!(count(&store), capacity);
    for i in 0..10 {
        assert!(store
            .sent_header(&MailKey(i.to_string()))
            .unwrap()
            .is_none());
    }
    for (i, expected) in batch.iter().enumerate().skip(10) {
        assert_eq!(
            store.sent_header(&MailKey(i.to_string())).unwrap(),
            Some(expected.clone())
        );
    }
    assert!(store.has_sent_receipt("uid", &MailKey("0".into())).unwrap());
}

#[test]
fn fresh_stores_use_v2_without_compatibility_views() {
    let store = SqliteStore::in_memory().unwrap();
    let db = store.db().unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_temp_master WHERE type='view'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert!(db.prepare("SELECT matter_input FROM verdicts").is_err());
    db.prepare("SELECT message,verdict,set_id FROM deferred_matter_mails")
        .unwrap();
}

#[test]
fn pending_messages_survive_cache_deletion_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("current.db");
    let store = SqliteStore::open(&target).unwrap();
    let message: Message = serde_json::from_value(serde_json::json!({
        "envelope":{"key":"test@example.com","at":{"id":"1","folder":"Inbox"},"from_name":"Sender","from_addr":"sender@example.test",
        "subject":"Pending","date":"2026-12-01","seen":true,"flagged":false,"has_attachment":false},
        "body_text":"Evidence","attachments":[],"references":[]})).unwrap();
    let mut v = verdict();
    v.body = VerdictBody::Judged {
        kind: Kind::UserAction,
        folder: None,
        content_class: "general".into(),
        suggest_delete: false,
        next_step: "Review".into(),
        deadline: None,
        events: vec![],
        attachment_unread: false,
    };
    store.publish_matter_mail(&message, &v).unwrap();
    store
        .db()
        .unwrap()
        .execute("DELETE FROM verdicts", [])
        .unwrap();
    drop(store);
    let reopened = SqliteStore::open(&target).unwrap();
    assert_eq!(reopened.matter_inputs().unwrap(), vec![(message, v)]);
}

/// The typed outbox states: transitions are checked in one place, and the states that can
/// never be stored are refused by the store itself.
#[test]
fn outbox_transitions_are_typed_and_checked_in_one_place() {
    use super::{outbox_transition, OutboxState};
    // Every allowed transition passes; everything else is refused.
    for (from, to, allowed) in [
        (OutboxState::Saving, OutboxState::Saved, true),
        (OutboxState::Saving, OutboxState::Unverified, true),
        (OutboxState::Saved, OutboxState::Deleting, true),
        (OutboxState::Deleting, OutboxState::Deleted, true),
        (OutboxState::Deleting, OutboxState::Unverified, true),
        (OutboxState::Pending, OutboxState::Discarded, true),
        (OutboxState::Pending, OutboxState::Sending, true),
        (OutboxState::Sending, OutboxState::Confirmed, true),
        (OutboxState::Sending, OutboxState::Unverified, true),
        (OutboxState::Sending, OutboxState::Rejected, true),
        (OutboxState::Saved, OutboxState::Saved, false),
        (OutboxState::Deleted, OutboxState::Pending, false),
        (OutboxState::Confirmed, OutboxState::Discarded, false),
        (OutboxState::Discarded, OutboxState::Pending, false),
    ] {
        let result = outbox_transition(from, to);
        assert_eq!(result.is_ok(), allowed, "{from:?} -> {to:?}");
    }
    // A claim may only take a pending row to sending or discarded.
    assert!(outbox_transition(
        stagecoach_types::OutboxState::Pending,
        stagecoach_types::OutboxState::Sending
    )
    .is_ok());
    assert!(outbox_transition(
        stagecoach_types::OutboxState::Pending,
        stagecoach_types::OutboxState::Discarded
    )
    .is_ok());
    for state in [
        OutboxState::Pending,
        OutboxState::Confirmed,
        OutboxState::Saved,
    ] {
        assert!(
            outbox_transition(OutboxState::Pending, state).is_err(),
            "{state:?}"
        );
    }
    // The helpers say what the walk and the views need.
    assert!(OutboxState::Unverified.is_uncertain());
    assert!(!OutboxState::Pending.is_uncertain());
    assert!(OutboxState::Confirmed.is_final());
    assert!(!OutboxState::Pending.is_final());
    assert!(OutboxState::Sending.is_submitted());
    assert!(!OutboxState::Discarded.is_submitted());
    assert_eq!(OutboxState::parse("saved"), Some(OutboxState::Saved));
    assert_eq!(OutboxState::parse("expired"), None);
}

#[test]
fn disk_connections_bound_page_cache_and_disable_mmap_without_changing_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.sqlite");
    for store in [
        SqliteStore::open(&path).unwrap(),
        SqliteStore::open_read_only(&path).unwrap(),
    ] {
        let db = store.db().unwrap();
        // 8 MiB of page cache (in KiB): enough for the joined change views of a long
        // history, still a firm bound on a small host.
        for (name, expected) in [("cache_size", -8192), ("mmap_size", 0), ("user_version", 2)] {
            let actual: i64 = db.pragma_query_value(None, name, |r| r.get(0)).unwrap();
            assert_eq!(actual, expected, "{name}");
        }
    }
}

/// Event reviews are one typed JSON value in the existing `settings` table: the format stays
/// at version 2, the list survives a reopen, and a value that cannot be read is never
/// mistaken for "nothing waits".
#[test]
fn event_reviews_are_typed_json_in_settings_without_a_schema_change() {
    use stagecoach_types::mail_event::{EventReview, EVENT_REVIEWS};
    let review = |index: usize, at: i64| EventReview {
        key: MailKey(format!("mail{index}@example.test")),
        event_index: index,
        title: format!("Visit {index}"),
        reason: "unconfirmed".into(),
        change_kind: EventChangeKind::Reschedule,
        start: "2026-12-11T10:00:00+11:00".into(),
        end: Some("2026-12-11T10:30:00+11:00".into()),
        has_attendees: false,
        confirmed: false,
        subject: "Your appointment".into(),
        sender: "clinic@example.test".into(),
        folder: INBOX.into(),
        recorded_at: at,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reviews.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    assert!(super::event_reviews(&store).unwrap().is_empty());
    assert_eq!(store.get_setting(EVENT_REVIEWS).unwrap(), None);
    let reviews = vec![review(1, 10), review(2, 10)];
    super::save_event_reviews(&store, &reviews).unwrap();
    assert_eq!(super::event_reviews(&store).unwrap(), reviews);
    // An empty list is stored as `[]`, and a reopen reads the same rows.
    super::save_event_reviews(&store, &[review(3, 11)]).unwrap();
    drop(store);
    let reopened = SqliteStore::open(&path).unwrap();
    assert_eq!(
        super::event_reviews(&reopened).unwrap(),
        vec![review(3, 11)]
    );
    super::save_event_reviews(&reopened, &[]).unwrap();
    assert_eq!(
        reopened.get_setting(EVENT_REVIEWS).unwrap().as_deref(),
        Some("[]")
    );
    assert!(super::event_reviews(&reopened).unwrap().is_empty());
    // Nothing was added to the schema: the settings table holds it under version 2.
    let version: i64 = reopened
        .db()
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 2);
    // Unreadable stored JSON is an error, never an empty list that would file reviewed mail.
    reopened.put_setting(EVENT_REVIEWS, "{not json").unwrap();
    assert!(super::event_reviews(&reopened).is_err());
    // A review names why its candidate waits; a confirmed private creation needs no review.
    let candidate = |confirmed: bool, kind: EventChangeKind| MailEventCandidate {
        title: "Visit".into(),
        start: "2026-12-11".into(),
        end: None,
        location: None,
        confirmed,
        has_attendees: false,
        change_kind: kind,
    };
    assert_eq!(
        candidate(true, EventChangeKind::Create).needs_review(),
        None
    );
    assert_eq!(
        candidate(false, EventChangeKind::Create).needs_review(),
        Some("unconfirmed")
    );
    assert_eq!(
        candidate(true, EventChangeKind::Reschedule).needs_review(),
        Some("reschedule")
    );
    assert_eq!(
        candidate(true, EventChangeKind::Cancel).needs_review(),
        Some("cancellation")
    );
    let mut invalid = candidate(true, EventChangeKind::Create);
    invalid.start = "next Tuesday".into();
    assert_eq!(invalid.needs_review(), Some("invalid_time"));
}

fn query_plan(store: &SqliteStore, sql: &str, args: impl rusqlite::Params) -> Vec<String> {
    let db = store.db().unwrap();
    let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    stmt.query_map(args, |r| r.get::<_, String>(3))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

#[test]
fn targeted_queries_use_indexes_without_table_scans_and_keep_read_only_clean() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("indexed.sqlite");
    let store = SqliteStore::open(&path).unwrap();

    let pending_all_plan = query_plan(
        &store,
        super::PENDING_OUTBOX_ALL_SQL,
        rusqlite::params!["owner", 100_i64],
    );
    let pending_all_text = pending_all_plan.join("\n");
    assert!(
        pending_all_text.contains("USING INDEX outbox_subject_pending"),
        "expected outbox_subject_pending in plan:\n{pending_all_text}"
    );
    assert!(
        !pending_all_text.contains("SCAN outbox"),
        "unexpected full table scan on outbox:\n{pending_all_text}"
    );
    assert!(
        !pending_all_text.contains("USE TEMP B-TREE"),
        "unexpected temp B-tree sort:\n{pending_all_text}"
    );

    let pending_set_plan = query_plan(
        &store,
        super::PENDING_OUTBOX_SET_SQL,
        rusqlite::params!["s1", "owner", 100_i64],
    );
    let pending_set_text = pending_set_plan.join("\n");
    assert!(
        pending_set_text.contains("USING INDEX outbox_set")
            || pending_set_text.contains("USING INDEX outbox_subject_pending"),
        "expected outbox_set or outbox_subject_pending in plan:\n{pending_set_text}"
    );
    assert!(
        !pending_set_text.contains("SCAN outbox"),
        "unexpected full table scan on outbox:\n{pending_set_text}"
    );

    let move_status_plan = query_plan(
        &store,
        super::SET_MOVE_STATUS_SQL,
        rusqlite::params![
            "s1",
            super::encode(&MoveState::Intent).unwrap(),
            super::encode(&MoveState::Unverified).unwrap()
        ],
    );
    let move_status_text = move_status_plan.join("\n");
    assert!(
        move_status_text.contains("USING INDEX move_set"),
        "expected move_set in plan:\n{move_status_text}"
    );
    assert!(
        !move_status_text.contains("SCAN moves"),
        "unexpected full table scan on moves:\n{move_status_text}"
    );

    let single_set_changes_plan = query_plan(
        &store,
        super::SINGLE_SET_CHANGES_SQL,
        rusqlite::params!["s1", "owner"],
    );
    let changes_text = single_set_changes_plan.join("\n");
    for idx in [
        "USING INDEX move_set",
        "USING INDEX calendar_set",
        "USING INDEX outbox_set",
    ] {
        assert!(
            changes_text.contains(idx),
            "expected {idx} in plan:\n{changes_text}"
        );
    }
    for scan in ["SCAN moves", "SCAN calendar_changes", "SCAN outbox"] {
        assert!(
            !changes_text.contains(scan),
            "unexpected {scan} in plan:\n{changes_text}"
        );
    }

    assert_eq!(
        super::encode(&MoveState::Intent).unwrap(),
        "\"intent\"",
        "OPEN_INTENTS_SQL and move_open_intents partial index predicate assume MoveState::Intent encodes as JSON \"intent\""
    );
    let open_intents_plan = query_plan(&store, super::OPEN_INTENTS_SQL, []);
    let open_intents_text = open_intents_plan.join("\n");
    assert!(
        open_intents_text.contains("USING INDEX move_open_intents"),
        "expected move_open_intents in plan:\n{open_intents_text}"
    );
    assert!(
        !open_intents_text.contains("USE TEMP B-TREE"),
        "unexpected temp B-tree sort:\n{open_intents_text}"
    );

    let settled_id = store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &MailKey("m-settled".into()),
                from: INBOX,
                to: ARCHIVE,
                via: "sync",
                at: 10,
                set_id: Some("s1"),
                label: None,
            },
            None,
        )
        .unwrap();
    store.finish_move(settled_id, MoveState::Executed).unwrap();
    let open_first = store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &MailKey("m-open-1".into()),
                from: INBOX,
                to: ARCHIVE,
                via: "sync",
                at: 11,
                set_id: Some("s1"),
                label: None,
            },
            None,
        )
        .unwrap();
    let open_second = store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &MailKey("m-open-2".into()),
                from: INBOX,
                to: ARCHIVE,
                via: "sync",
                at: 12,
                set_id: Some("s1"),
                label: None,
            },
            None,
        )
        .unwrap();

    // Existing v2 database lacking outbox_subject_pending and move_open_intents:
    // open_read_only must not write DDL, and open() must recreate both indexes
    // while keeping user_version == 2.
    {
        let db = store.db().unwrap();
        db.execute("DROP INDEX outbox_subject_pending", []).unwrap();
        db.execute("DROP INDEX move_open_intents", []).unwrap();
    }
    drop(store);

    let ro = SqliteStore::open_read_only(&path).unwrap();
    let has_index = |s: &SqliteStore, name: &str| -> bool {
        s.db()
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
                [name],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert!(!has_index(&ro, "outbox_subject_pending"));
    assert!(!has_index(&ro, "move_open_intents"));
    assert!(ro.pending_outbox(None, "owner", 0).unwrap().is_empty());
    let ro_open_ids: Vec<i64> = ro
        .open_intents()
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(ro_open_ids, vec![open_first, open_second]);
    drop(ro);

    let rw = SqliteStore::open(&path).unwrap();
    assert!(has_index(&rw, "outbox_subject_pending"));
    assert!(has_index(&rw, "move_open_intents"));
    let rw_open_ids: Vec<i64> = rw
        .open_intents()
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(rw_open_ids, vec![open_first, open_second]);
    let version: i64 = rw
        .db()
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 2);
}

#[test]
fn pending_outbox_and_set_move_status_match_full_change_semantics() {
    let store = SqliteStore::in_memory().unwrap();
    let now = 1_000;

    let make_outbox = |id: &str,
                       set_id: &str,
                       subject: &str,
                       kind: OutboxKind,
                       state: OutboxState,
                       expires: i64| OutboxRecord {
        id: id.into(),
        set_id: set_id.into(),
        subject: subject.into(),
        kind,
        state,
        payload: "{\"body\":\"hello\"}".into(),
        backend_id: None,
        token_hash: None,
        expires,
        result: None,
        at: 500,
    };

    // Pending rows across kinds, sets, expiry boundaries, subjects, and closed sets.
    store
        .insert_outbox(&make_outbox(
            "p-first",
            "set-a",
            "owner",
            OutboxKind::Send,
            OutboxState::Pending,
            now + 1,
        ))
        .unwrap();
    store
        .insert_outbox(&make_outbox(
            "p-expired-eq",
            "set-a",
            "owner",
            OutboxKind::Send,
            OutboxState::Pending,
            now,
        ))
        .unwrap();
    store
        .insert_outbox(&make_outbox(
            "p-expired-lt",
            "set-a",
            "owner",
            OutboxKind::Event,
            OutboxState::Pending,
            now - 10,
        ))
        .unwrap();
    store
        .insert_outbox(&make_outbox(
            "p-other-subject",
            "set-a",
            "stranger",
            OutboxKind::Send,
            OutboxState::Pending,
            now + 50,
        ))
        .unwrap();
    store
        .insert_outbox(&make_outbox(
            "p-closed-set",
            "set-closed",
            "owner",
            OutboxKind::Event,
            OutboxState::Pending,
            now + 50,
        ))
        .unwrap();
    store.close_set("set-closed", "owner", now).unwrap();
    store
        .insert_outbox(&make_outbox(
            "p-second",
            "set-b",
            "owner",
            OutboxKind::Event,
            OutboxState::Pending,
            now + 10,
        ))
        .unwrap();
    store
        .insert_outbox(&make_outbox(
            "p-third",
            "set-a",
            "owner",
            OutboxKind::Draft,
            OutboxState::Pending,
            now + 20,
        ))
        .unwrap();

    // Non-pending states should never appear in pending_outbox.
    for (idx, state) in [
        OutboxState::Sending,
        OutboxState::Confirmed,
        OutboxState::Unverified,
        OutboxState::Discarded,
        OutboxState::Rejected,
        OutboxState::Saving,
        OutboxState::Saved,
        OutboxState::Deleting,
        OutboxState::Deleted,
    ]
    .into_iter()
    .enumerate()
    {
        store
            .insert_outbox(&make_outbox(
                &format!("non-pending-{idx}"),
                "set-a",
                "owner",
                OutboxKind::Send,
                state,
                now + 100,
            ))
            .unwrap();
    }

    assert_eq!(
        store.pending_outbox(None, "owner", now).unwrap(),
        vec![
            PendingOutbox {
                id: "p-first".into(),
                set_id: "set-a".into(),
                expires: now + 1,
            },
            PendingOutbox {
                id: "p-second".into(),
                set_id: "set-b".into(),
                expires: now + 10,
            },
            PendingOutbox {
                id: "p-third".into(),
                set_id: "set-a".into(),
                expires: now + 20,
            },
        ]
    );
    assert_eq!(
        store.pending_outbox(Some("set-a"), "owner", now).unwrap(),
        vec![
            PendingOutbox {
                id: "p-first".into(),
                set_id: "set-a".into(),
                expires: now + 1,
            },
            PendingOutbox {
                id: "p-third".into(),
                set_id: "set-a".into(),
                expires: now + 20,
            },
        ]
    );
    assert!(store
        .pending_outbox(Some("set-closed"), "owner", now)
        .unwrap()
        .is_empty());
    assert_eq!(
        store.pending_outbox(None, "stranger", now).unwrap(),
        vec![PendingOutbox {
            id: "p-other-subject".into(),
            set_id: "set-a".into(),
            expires: now + 50,
        }]
    );

    // Move states across sets.
    fn move_intent<'a>(key: &'a MailKey, set: &'a str, at: i64) -> MoveIntent<'a> {
        MoveIntent {
            key,
            from: INBOX,
            to: ARCHIVE,
            via: "mcp",
            at,
            set_id: Some(set),
            label: None,
        }
    }
    let m_exec = store
        .begin_move(move_intent(&MailKey("m1".into()), "moves-clean", now), None)
        .unwrap();
    store.finish_move(m_exec, MoveState::Executed).unwrap();
    store
        .record_rejected(move_intent(&MailKey("m2".into()), "moves-clean", now))
        .unwrap();
    assert_eq!(
        store.set_move_status("moves-clean").unwrap(),
        SetMoveStatus {
            has_intent_move: false,
            has_unverified_move: false,
        }
    );

    let _m_intent = store
        .begin_move(
            move_intent(&MailKey("m3".into()), "moves-intent", now),
            None,
        )
        .unwrap();
    assert_eq!(
        store.set_move_status("moves-intent").unwrap(),
        SetMoveStatus {
            has_intent_move: true,
            has_unverified_move: false,
        }
    );

    let m_unv = store
        .begin_move(
            move_intent(&MailKey("m4".into()), "moves-unverified", now),
            None,
        )
        .unwrap();
    store.finish_move(m_unv, MoveState::Unverified).unwrap();
    assert_eq!(
        store.set_move_status("moves-unverified").unwrap(),
        SetMoveStatus {
            has_intent_move: false,
            has_unverified_move: true,
        }
    );

    let _m_both_1 = store
        .begin_move(move_intent(&MailKey("m5".into()), "moves-both", now), None)
        .unwrap();
    let m_both_2 = store
        .begin_move(move_intent(&MailKey("m6".into()), "moves-both", now), None)
        .unwrap();
    store.finish_move(m_both_2, MoveState::Unverified).unwrap();
    assert_eq!(
        store.set_move_status("moves-both").unwrap(),
        SetMoveStatus {
            has_intent_move: true,
            has_unverified_move: true,
        }
    );

    // Single-set changes() returns rows in seq DESC order and respects subject isolation.
    let set_a_owner = store.changes(Some("set-a"), "owner").unwrap();
    assert!(set_a_owner.iter().all(|row| match row {
        ChangeRecord::Outbox(o) => o.set_id == "set-a" && o.subject == "owner",
        _ => false,
    }));
    assert_eq!(set_a_owner.len(), 13);
    let set_a_stranger = store.changes(Some("set-a"), "stranger").unwrap();
    assert_eq!(set_a_stranger.len(), 1);
}

#[test]
#[ignore = "manual large-history micro-benchmark"]
fn targeted_queries_stay_fast_with_large_history_and_64k_payloads() {
    let store = SqliteStore::in_memory().unwrap();
    let now = 2_000;
    let big_payload = format!("{{\"body\":\"{}\"}}", "a".repeat(65_000));

    // Seed thousands of historical rows across moves and 64 KiB outbox payloads in one transaction.
    {
        let mut db = store.db().unwrap();
        let tx = super::write_transaction(&mut db).unwrap();
        let executed = super::encode(&MoveState::Executed).unwrap();
        let mut seq = 1_i64;
        for i in 0..1_500 {
            tx.execute(
                "INSERT INTO moves(key,source,destination,via,state,at,set_id,seq)
                 VALUES(?1,'Inbox','Archive','sync',?2,1000,?3,?4)",
                rusqlite::params![
                    format!("hist-{i}@example.test"),
                    executed,
                    format!("old-set-{}", i / 5),
                    seq
                ],
            )
            .unwrap();
            seq += 1;
        }
        for i in 0..250 {
            tx.execute(
                "INSERT INTO outbox(id,set_id,subject,kind,state,payload,expires,at,seq)
                 VALUES(?1,?2,'owner','send','confirmed',?3,1500,1000,?4)",
                rusqlite::params![
                    format!("hist-outbox-{i}"),
                    format!("old-outbox-set-{i}"),
                    big_payload,
                    seq
                ],
            )
            .unwrap();
            seq += 1;
        }
        tx.execute("UPDATE change_seq SET next=?1 WHERE slot=0", [seq])
            .unwrap();
        tx.commit().unwrap();
    }

    // Add one active set with a pending 64 KiB outbox item and one executed move.
    store
        .insert_outbox(&OutboxRecord {
            id: "active-pending".into(),
            set_id: "active-set".into(),
            subject: "owner".into(),
            kind: OutboxKind::Send,
            state: OutboxState::Pending,
            payload: big_payload,
            backend_id: None,
            token_hash: None,
            expires: now + 600,
            result: None,
            at: now,
        })
        .unwrap();
    let move_id = store
        .begin_move(
            MoveIntent {
                key: &MailKey("active@example.test".into()),
                from: INBOX,
                to: ARCHIVE,
                via: "mcp",
                at: now,
                set_id: Some("active-set"),
                label: None,
            },
            None,
        )
        .unwrap();
    store.finish_move(move_id, MoveState::Executed).unwrap();

    let t_full = std::time::Instant::now();
    let full_rows = store.changes(None, "owner").unwrap();
    let full_elapsed = t_full.elapsed();
    assert!(!full_rows.is_empty());

    let t_summaries = std::time::Instant::now();
    let summaries = store.recent_set_summaries("owner").unwrap();
    let summaries_elapsed = t_summaries.elapsed();
    assert_eq!(summaries.len(), 20);
    assert_eq!(summaries[0].set_id, "active-set");

    let t_pending_all = std::time::Instant::now();
    let pending_all = store.pending_outbox(None, "owner", now).unwrap();
    let pending_all_elapsed = t_pending_all.elapsed();
    assert_eq!(pending_all.len(), 1);
    assert_eq!(pending_all[0].id, "active-pending");

    let t_pending_set = std::time::Instant::now();
    let pending_set = store
        .pending_outbox(Some("active-set"), "owner", now)
        .unwrap();
    let pending_set_elapsed = t_pending_set.elapsed();
    assert_eq!(pending_set, pending_all);

    let t_move_status = std::time::Instant::now();
    let status = store.set_move_status("active-set").unwrap();
    let move_status_elapsed = t_move_status.elapsed();
    assert_eq!(status, SetMoveStatus::default());

    let t_single_changes = std::time::Instant::now();
    let single_changes = store.changes(Some("active-set"), "owner").unwrap();
    let single_changes_elapsed = t_single_changes.elapsed();
    assert_eq!(single_changes.len(), 2);

    eprintln!(
        "benchmark (1500 moves + 250x64KiB outbox): changes(None)={full_elapsed:?}, \
         recent_set_summaries={summaries_elapsed:?}, \
         pending_outbox(None)={pending_all_elapsed:?}, \
         pending_outbox(Some)={pending_set_elapsed:?}, \
         set_move_status={move_status_elapsed:?}, \
         changes(Some)={single_changes_elapsed:?}"
    );
}

#[test]
#[ignore = "manual matter-read micro-benchmark"]
fn matter_reads_and_delivery_benchmark() {
    use stagecoach_types::matter::*;

    let store = SqliteStore::in_memory().unwrap();
    let count = 500;
    let mut records = Vec::with_capacity(count);
    for i in 0..count {
        let uid = format!("matter-{i:04}");
        let keys = vec![
            MatterKey {
                kind: KeyKind::Mid,
                value: format!("mid-{i}@example.test"),
            },
            MatterKey {
                kind: KeyKind::Order,
                value: format!("ORD-{i:04}"),
            },
            MatterKey {
                kind: KeyKind::Ticket,
                value: format!("TKT-{i:04}"),
            },
            MatterKey {
                kind: KeyKind::Quote,
                value: format!("Q-{i:04}"),
            },
        ];
        let mails = (0..3)
            .map(|j| LinkedMail {
                key: MailKey(format!("mail-{i:04}-{j}@example.test")),
                message_id: Some(format!("<m-{i:04}-{j}@example.test>")),
                ask: Some(format!("Follow up step {j}")),
                sender_domain: Some("example.test".into()),
                sent_at: None,
            })
            .collect();
        let outcomes = if i < 10 {
            vec![Outcome {
                receipt: Some((i + 1) as i64),
                id: format!("out-{i:04}"),
                description: format!("Outcome {i}"),
                decision: true,
                status_changed: false,
            }]
        } else {
            vec![]
        };
        records.push(Record {
            matter: Matter {
                uid,
                title: format!("Matter {i}"),
                kind: MatterKind::UserAction,
                state: State::Open,
                keys,
                mails,
            },
            calendar: "Tasks".into(),
            question: None,
            mem_pointer: None,
            cache: Cache {
                outcomes,
                ..Cache::default()
            },
        });
    }
    store
        .publish_matter_census(
            &records,
            &std::collections::BTreeSet::from(["Tasks".into()]),
        )
        .unwrap();

    // 11 samples of SqliteStore::matters()
    let mut samples = Vec::with_capacity(11);
    for _ in 0..11 {
        let t = std::time::Instant::now();
        let loaded = store.matters().unwrap();
        let elapsed = t.elapsed();
        assert_eq!(loaded.len(), count);
        samples.push(elapsed);
    }
    samples.sort();
    let median = samples[samples.len() / 2];

    // Measure 10 pending deliveries (claim + single-uid lookup + finish_matter_delivery)
    let deliveries = store.matter_deliveries().unwrap();
    assert_eq!(deliveries.len(), 10);
    let t_deliveries = std::time::Instant::now();
    for d in &deliveries {
        assert!(store.claim_matter_delivery(&d.outcome.id, "bench").unwrap());
        let found = store.matter(&d.uid).unwrap();
        assert!(found.is_some());
        store
            .finish_matter_delivery(d, "bench", &format!("ptr-{}", d.outcome.id))
            .unwrap();
    }
    let deliveries_elapsed = t_deliveries.elapsed();

    eprintln!(
        "matter benchmark (500 matters, 4 keys + 3 mails each, 11 samples): \
         matters() median={median:?} (min={:?}, max={:?}), \
         10x delivery_loop={deliveries_elapsed:?}",
        samples.first().unwrap(),
        samples.last().unwrap()
    );
}

#[test]
fn matter_keys_index_plan_and_legacy_v2_reopen() {
    use stagecoach_types::matter::*;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("matters-v2.sqlite");
    let store = SqliteStore::open(&path).unwrap();

    let select_plan = query_plan(
        &store,
        super::matter_store::SELECT_MATTER_KEYS_BY_UID_SQL,
        rusqlite::params!["m1"],
    )
    .join("\n");
    assert!(
        select_plan.contains("SEARCH matter_keys USING INDEX matter_key_uid (uid=?)"),
        "expected matter_key_uid index search for SELECT:\n{select_plan}"
    );
    assert!(
        !select_plan.contains("SCAN matter_keys"),
        "unexpected full table scan on matter_keys for SELECT:\n{select_plan}"
    );
    assert!(
        !select_plan.contains("USE TEMP B-TREE"),
        "unexpected temp B-tree sort on matter_keys for SELECT:\n{select_plan}"
    );

    let delete_plan = query_plan(
        &store,
        super::matter_store::DELETE_MATTER_KEYS_BY_UID_SQL,
        rusqlite::params!["m1"],
    )
    .join("\n");
    assert!(
        delete_plan.contains("SEARCH matter_keys USING INDEX matter_key_uid (uid=?)")
            || delete_plan
                .contains("SEARCH matter_keys USING COVERING INDEX matter_key_uid (uid=?)"),
        "expected matter_key_uid index search for DELETE:\n{delete_plan}"
    );
    assert!(
        !delete_plan.contains("SCAN matter_keys"),
        "unexpected full table scan on matter_keys for DELETE:\n{delete_plan}"
    );

    let record = Record {
        matter: Matter {
            uid: "m1".into(),
            title: "Follow up".into(),
            kind: MatterKind::UserAction,
            state: State::Open,
            keys: vec![
                MatterKey {
                    kind: KeyKind::Order,
                    value: "ORD-1".into(),
                },
                MatterKey {
                    kind: KeyKind::Ticket,
                    value: "TKT-2".into(),
                },
            ],
            mails: vec![LinkedMail {
                key: MailKey("m1@example.test".into()),
                message_id: Some("<m1@example.test>".into()),
                ask: Some("Reply".into()),
                sender_domain: Some("example.test".into()),
                sent_at: None,
            }],
        },
        calendar: "Tasks".into(),
        question: None,
        mem_pointer: None,
        cache: Cache::default(),
    };
    store.save_matter(&record).unwrap();

    // Simulate a legacy v2 database created before matter_key_uid existed.
    store
        .db()
        .unwrap()
        .execute("DROP INDEX matter_key_uid", [])
        .unwrap();
    drop(store);

    let has_index = |s: &SqliteStore| -> bool {
        s.db()
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='matter_key_uid')",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };

    // Read-only open must not execute DDL, yet bulk matters() and single matter() still work.
    let ro = SqliteStore::open_read_only(&path).unwrap();
    assert!(!has_index(&ro));
    let ro_all = ro.matters().unwrap();
    assert_eq!(ro_all.len(), 1);
    let ro_one = ro.matter("m1").unwrap().expect("m1 should exist");
    assert_eq!(ro_one.matter.keys, ro_all[0].matter.keys);
    assert_eq!(ro_one.matter.mails, ro_all[0].matter.mails);
    assert!(ro.matter("missing").unwrap().is_none());
    drop(ro);

    // Writable open adds matter_key_uid while keeping user_version == 2.
    let rw = SqliteStore::open(&path).unwrap();
    assert!(has_index(&rw));
    let version: i64 = rw
        .db()
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 2);
    let rw_one = rw.matter("m1").unwrap().expect("m1 should exist");
    assert_eq!(rw_one.matter.keys, record.matter.keys);
    assert_eq!(rw_one.matter.mails, record.matter.mails);
}

#[test]
fn filtered_calendar_queries_use_index_and_match_fallback_semantics() {
    use stagecoach_types::calendar::*;

    let store = SqliteStore::in_memory().unwrap();

    // Verify calendar_changes_in_set_after uses the calendar_set(set_id, id) index.
    let plan = query_plan(
        &store,
        super::CALENDAR_CHANGES_IN_SET_AFTER_SQL,
        rusqlite::params!["set-a", 0_i64],
    );
    let plan_text = plan.join("\n");
    assert!(
        plan_text.contains("USING INDEX calendar_set"),
        "expected calendar_set index in plan:\n{plan_text}"
    );
    assert!(
        !plan_text.contains("SCAN calendar_changes"),
        "unexpected full table scan on calendar_changes:\n{plan_text}"
    );

    // Verify PRAGMA user_version remains 2.
    let version: i64 = store
        .db()
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 2);

    let make_event = |uid: &str, id: &str, cal: &str, rev: Option<&str>, comp: Component| Event {
        id: id.into(),
        uid: uid.into(),
        recurrence_id: None,
        recurring: false,
        component: comp,
        timezone: Some("UTC".into()),
        organizer: None,
        sequence: 0,
        status: None,
        transparency: None,
        calendar: cal.into(),
        title: format!("Item {uid}"),
        start: (comp == Component::Event)
            .then(|| EventTime::DateTime("2026-11-15T01:00:00Z".into())),
        end: (comp == Component::Event).then(|| EventTime::DateTime("2026-11-15T02:00:00Z".into())),
        due: None,
        completed: None,
        priority: None,
        location: None,
        description: None,
        attendees: vec![],
        recurrence: None,
        revision: rev.map(str::to_owned),
        source: None,
        busy: comp == Component::Event,
    };
    let snap = |event: Event| CalendarSnapshot {
        event,
        source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
    };
    let base_change = |set_id: Option<&str>, cal: &str, op: &str| CalendarChange {
        matter_edit: false,
        matter_origin: None,
        transfer_matter: None,
        restore_origin: None,
        at: Some(1_000),
        set_id: set_id.map(str::to_owned),
        id: 0,
        calendar: cal.into(),
        operation: op.into(),
        before: None,
        proposed: None,
        mutation: None,
        undo: None,
        reverses: None,
        undone_by: None,
        rejected: false,
    };

    // 1. Interrupted intent (finished = 0)
    let mut interrupted = base_change(Some("set-a"), "cal-1", "create");
    interrupted.proposed = Some(snap(make_event(
        "ev-int",
        "",
        "cal-1",
        None,
        Component::Event,
    )));
    let id_interrupted = store.begin_calendar(&interrupted).unwrap();

    // 2. Queued write (finished = 1, mutation = Queued)
    let mut queued = base_change(Some("set-a"), "cal-1", "create");
    queued.proposed = Some(snap(make_event(
        "ev-q",
        "",
        "cal-1",
        None,
        Component::Event,
    )));
    let id_queued = store.begin_calendar(&queued).unwrap();
    queued.id = id_queued;
    queued.mutation = Some(CalendarMutation::Queued {
        object_id: "obj-q".into(),
    });
    store.finish_calendar(&queued).unwrap();

    // 3. Unconfirmed write (finished = 1, mutation = Unconfirmed)
    let mut unconfirmed = base_change(Some("set-a"), "cal-1", "create");
    unconfirmed.proposed = Some(snap(make_event(
        "ev-unc",
        "",
        "cal-1",
        None,
        Component::Event,
    )));
    let id_unconfirmed = store.begin_calendar(&unconfirmed).unwrap();
    unconfirmed.id = id_unconfirmed;
    unconfirmed.mutation = Some(CalendarMutation::Unconfirmed { object_id: None });
    store.finish_calendar(&unconfirmed).unwrap();

    // 4. Rejected create for ev-dup (should be ignored by pending & latest_calendar_create)
    let mut rej = base_change(Some("set-a"), "cal-1", "create");
    rej.proposed = Some(snap(make_event(
        "ev-dup",
        "",
        "cal-1",
        None,
        Component::Event,
    )));
    let id_rej = store.begin_calendar(&rej).unwrap();
    rej.id = id_rej;
    rej.rejected = true;
    store.finish_calendar(&rej).unwrap();

    // 5. Applied event create (older) and second applied event create (newer) for ev-dup
    let mut c1 = base_change(Some("set-a"), "cal-1", "create");
    c1.proposed = Some(snap(make_event(
        "ev-dup",
        "",
        "cal-1",
        None,
        Component::Event,
    )));
    let id_c1 = store.begin_calendar(&c1).unwrap();
    c1.id = id_c1;
    c1.mutation = Some(CalendarMutation::Applied {
        object_id: "obj-1".into(),
        event: Some(make_event(
            "ev-dup",
            "obj-1",
            "cal-1",
            Some("r1"),
            Component::Event,
        )),
    });
    c1.undo = Some(CalendarUndo::Created {
        calendar: "cal-1".into(),
        id: "obj-1".into(),
        revision: "r1".into(),
    });
    store.finish_calendar(&c1).unwrap();

    let mut c2 = base_change(Some("set-a"), "cal-1", "create");
    c2.proposed = Some(snap(make_event(
        "ev-dup",
        "",
        "cal-1",
        None,
        Component::Event,
    )));
    let id_c2 = store.begin_calendar(&c2).unwrap();
    c2.id = id_c2;
    c2.mutation = Some(CalendarMutation::Applied {
        object_id: "obj-2".into(),
        event: Some(make_event(
            "ev-dup",
            "obj-2",
            "cal-1",
            Some("r2"),
            Component::Event,
        )),
    });
    store.finish_calendar(&c2).unwrap();

    // 5b. Rejected reversal of c1 (in set-a): finish_calendar_result clears SQL `reverses`
    // to NULL while leaving `$.reverses` in JSON body. Must be excluded by
    // calendar_changes_in_set_after and pending_calendar_changes.
    let mut rej_rev_c1 = base_change(Some("set-a"), "cal-1", "delete");
    rej_rev_c1.reverses = Some(id_c1);
    let id_rej_rev_c1 = store.begin_calendar(&rej_rev_c1).unwrap();
    rej_rev_c1.id = id_rej_rev_c1;
    rej_rev_c1.rejected = true;
    store.finish_calendar(&rej_rev_c1).unwrap();
    let sql_reverses_col: Option<i64> = store
        .db()
        .unwrap()
        .query_row(
            "SELECT reverses FROM calendar_changes WHERE id = ?1",
            [id_rej_rev_c1],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sql_reverses_col, None);

    // 6. Reversal of c1 (in set-a, reverses = Some(id_c1)) -> marks c1.undone_by
    let mut rev_c1 = base_change(Some("set-a"), "cal-1", "delete");
    rev_c1.reverses = Some(id_c1);
    let id_rev_c1 = store.begin_calendar(&rev_c1).unwrap();
    rev_c1.id = id_rev_c1;
    rev_c1.mutation = Some(CalendarMutation::Applied {
        object_id: "obj-1".into(),
        event: None,
    });
    store.finish_calendar(&rev_c1).unwrap();

    // 7. Applied todo create + transfer_matter
    let mut todo_create = base_change(Some("set-b"), "todo-cal", "create");
    todo_create.transfer_matter = Some("matter-1".into());
    todo_create.proposed = Some(snap(make_event(
        "todo-1",
        "",
        "todo-cal",
        None,
        Component::Todo,
    )));
    let id_todo_create = store.begin_calendar(&todo_create).unwrap();
    todo_create.id = id_todo_create;
    todo_create.mutation = Some(CalendarMutation::Applied {
        object_id: "t-obj-1".into(),
        event: Some(make_event(
            "todo-1",
            "t-obj-1",
            "todo-cal",
            Some("tr1"),
            Component::Todo,
        )),
    });
    store.finish_calendar(&todo_create).unwrap();

    let add_applied_todo_update = |uid: &str, obj_id: &str, cal: &str, rev: &str| -> i64 {
        let mut u = base_change(Some("set-b"), cal, "update");
        u.matter_edit = true;
        u.before = Some(snap(make_event(
            uid,
            obj_id,
            cal,
            Some("prev"),
            Component::Todo,
        )));
        u.proposed = Some(snap(make_event(
            uid,
            obj_id,
            cal,
            Some("prev"),
            Component::Todo,
        )));
        let id = store.begin_calendar(&u).unwrap();
        u.id = id;
        u.mutation = Some(CalendarMutation::Applied {
            object_id: obj_id.into(),
            event: Some(make_event(uid, obj_id, cal, Some(rev), Component::Todo)),
        });
        store.finish_calendar(&u).unwrap();
        id
    };

    // 8. Applied todo updates: exact match + cross-product / calendar / id mismatch decoys
    let id_todo_update = add_applied_todo_update("todo-1", "t-obj-1", "todo-cal", "tr2");
    let id_todo_update_2 = add_applied_todo_update("todo-2", "t-obj-2", "todo-cal", "tr3");
    // Cross-product decoy: uid from todo-1 paired with revision from todo-2.
    let _id_cross_product_decoy = add_applied_todo_update("todo-1", "t-obj-1", "todo-cal", "tr3");
    // Calendar mismatch decoy: same uid/id/rev as todo-1, different calendar.
    let _id_cal_mismatch_decoy = add_applied_todo_update("todo-1", "t-obj-1", "other-cal", "tr2");
    // Object id mismatch decoy: same uid/cal/rev as todo-1, different id.
    let _id_obj_mismatch_decoy = add_applied_todo_update("todo-1", "other-obj", "todo-cal", "tr2");
    // Overflow chunk (>200 revisions) match + cross-product decoy.
    let id_overflow_match = add_applied_todo_update("todo-205", "t-obj-205", "todo-cal", "tr205");
    let _id_overflow_cross_decoy =
        add_applied_todo_update("todo-205", "t-obj-205", "todo-cal", "tr206");

    // 9. Matter metadata receipt committing id_todo_create and id_todo_update
    let record = stagecoach_types::matter::Record {
        matter: stagecoach_types::matter::Matter {
            uid: "matter-1".into(),
            title: "Matter 1".into(),
            kind: stagecoach_types::matter::MatterKind::UserAction,
            state: stagecoach_types::matter::State::Open,
            keys: vec![],
            mails: vec![],
        },
        calendar: "todo-cal".into(),
        cache: Default::default(),
        question: None,
        mem_pointer: None,
    };
    let mut matter_receipt = base_change(Some("set-b"), "todo-cal", "matter");
    matter_receipt.mutation = Some(CalendarMutation::Applied {
        object_id: "matter-1".into(),
        event: None,
    });
    matter_receipt.undo = Some(CalendarUndo::Matter {
        uid: "matter-1".into(),
        version: "v1".into(),
        steps: vec![id_todo_create, id_todo_update],
        previous: None,
    });
    store
        .commit_matter_changes("matter-1", Some(&record), &matter_receipt, &[])
        .unwrap();

    // Thin fallback wrapper delegating only calendar_change/calendar_changes so every
    // filtered query runs the default stagecoach_types::Store trait implementation.
    use stagecoach_types::anyhow_free::Result as StoreResult;
    struct FallbackStore<'a>(&'a SqliteStore);
    impl Store for FallbackStore<'_> {
        fn calendar_change(&self, id: i64) -> StoreResult<Option<CalendarChange>> {
            self.0.calendar_change(id)
        }
        fn calendar_changes(&self) -> StoreResult<Vec<CalendarChange>> {
            self.0.calendar_changes()
        }
        fn matter_deliveries(&self) -> StoreResult<Vec<matter::Delivery>> {
            unimplemented!()
        }
        fn claim_matter_delivery(&self, _: &str, _: &str) -> StoreResult<bool> {
            unimplemented!()
        }
        fn finish_matter_delivery(
            &self,
            _: &matter::Delivery,
            _: &str,
            _: &str,
        ) -> StoreResult<()> {
            unimplemented!()
        }
        fn publish_judgment(&self, _: &Verdict, _: Option<&Message>) -> StoreResult<()> {
            unimplemented!()
        }
        fn matter_mail_location(&self, _: &MailKey) -> StoreResult<Option<MoveRecord>> {
            unimplemented!()
        }
        fn matter_inputs(&self) -> StoreResult<Vec<MatterInput>> {
            unimplemented!()
        }
        fn sent_header(&self, _: &MailKey) -> StoreResult<Option<Message>> {
            unimplemented!()
        }
        fn cache_sent_header(&self, _: &Message) -> StoreResult<()> {
            unimplemented!()
        }
        fn has_sent_receipt(&self, _: &str, _: &MailKey) -> StoreResult<bool> {
            unimplemented!()
        }
        fn finish_matter_mail(&self, _: &MailKey) -> StoreResult<()> {
            unimplemented!()
        }
        fn commit_matter_changes(
            &self,
            _: &str,
            _: Option<&matter::Record>,
            _: &CalendarChange,
            _: &[i64],
        ) -> StoreResult<CalendarChange> {
            unimplemented!()
        }
        fn matters(&self) -> StoreResult<Vec<matter::Record>> {
            unimplemented!()
        }
        fn matter_census(&self) -> StoreResult<matter::MatterCensus> {
            unimplemented!()
        }
        fn publish_matter_census(
            &self,
            _: &[matter::Record],
            _: &std::collections::BTreeSet<String>,
        ) -> StoreResult<()> {
            unimplemented!()
        }
        fn changes(&self, _: Option<&str>, _: &str) -> StoreResult<Vec<ChangeRecord>> {
            unimplemented!()
        }
        fn close_set(&self, _: &str, _: &str, _: i64) -> StoreResult<()> {
            unimplemented!()
        }
        fn set_is_closed(&self, _: &str) -> StoreResult<bool> {
            unimplemented!()
        }
        fn insert_outbox(&self, _: &OutboxRecord) -> StoreResult<()> {
            unimplemented!()
        }
        fn replace_pending_mail(
            &self,
            _: &str,
            _: &[u8],
            _: i64,
            _: &OutboxRecord,
        ) -> StoreResult<()> {
            unimplemented!()
        }
        fn outbox(&self, _: &str) -> StoreResult<Option<OutboxRecord>> {
            unimplemented!()
        }
        fn list_outbox(&self, _: Option<&str>, _: &str) -> StoreResult<Vec<OutboxRecord>> {
            unimplemented!()
        }
        fn claim_outbox(
            &self,
            _: &str,
            _: &str,
            _: &[u8],
            _: i64,
            _: OutboxState,
        ) -> StoreResult<bool> {
            unimplemented!()
        }
        fn finish_outbox(
            &self,
            _: &str,
            _: OutboxState,
            _: OutboxState,
            _: Option<&str>,
            _: Option<&str>,
        ) -> StoreResult<()> {
            unimplemented!()
        }
        fn begin_calendar(&self, _: &CalendarChange) -> StoreResult<i64> {
            unimplemented!()
        }
        fn finish_calendar(&self, _: &CalendarChange) -> StoreResult<()> {
            unimplemented!()
        }
        fn confirm_matter_step(&self, _: &CalendarChange) -> StoreResult<()> {
            unimplemented!()
        }
        fn get_setting(&self, _: &str) -> StoreResult<Option<String>> {
            unimplemented!()
        }
        fn put_setting(&self, _: &str, _: &str) -> StoreResult<()> {
            unimplemented!()
        }
        fn verdict(&self, _: &MailKey) -> StoreResult<Option<Verdict>> {
            unimplemented!()
        }
        fn put_verdict(&self, _: &Verdict) -> StoreResult<()> {
            unimplemented!()
        }
        fn unjudgeable(&self) -> StoreResult<Vec<Verdict>> {
            unimplemented!()
        }
        fn begin_move(&self, _: MoveIntent<'_>, _: Option<i64>) -> StoreResult<i64> {
            unimplemented!()
        }
        fn finish_move(&self, _: i64, _: MoveState) -> StoreResult<()> {
            unimplemented!()
        }
        fn record_rejected(&self, _: MoveIntent<'_>) -> StoreResult<i64> {
            unimplemented!()
        }
        fn open_intents(&self) -> StoreResult<Vec<MoveRecord>> {
            unimplemented!()
        }
        fn get_move(&self, _: i64) -> StoreResult<Option<MoveRecord>> {
            unimplemented!()
        }
        fn last_move(&self, _: &MailKey) -> StoreResult<Option<MoveRecord>> {
            unimplemented!()
        }
        fn recent_moves(&self, _: usize) -> StoreResult<Vec<MoveRecord>> {
            unimplemented!()
        }
        fn set_hands_off(&self, _: &MailKey, _: i64) -> StoreResult<()> {
            unimplemented!()
        }
        fn is_hands_off(&self, _: &MailKey) -> StoreResult<bool> {
            unimplemented!()
        }
        fn recent_corrections(&self, _: usize) -> StoreResult<Vec<Correction>> {
            unimplemented!()
        }
        fn mem_lock(&self) -> StoreResult<Box<dyn Send>> {
            unimplemented!()
        }
        fn lock(&self) -> StoreResult<Box<dyn Send>> {
            unimplemented!()
        }
    }
    let fallback = FallbackStore(&store);
    fn json_val<T: serde::Serialize>(value: &T) -> serde_json::Value {
        serde_json::to_value(value).unwrap()
    }

    // Compare SqliteStore filtered queries against both FallbackStore and exact expectations.
    let pending = store.pending_calendar_changes().unwrap();
    assert_eq!(
        json_val(&pending),
        json_val(&fallback.pending_calendar_changes().unwrap())
    );
    let pending_ids: Vec<i64> = pending.iter().map(|c| c.id).collect();
    assert_eq!(pending_ids, vec![id_interrupted, id_queued, id_unconfirmed]);

    let in_set_after = store
        .calendar_changes_in_set_after("set-a", id_unconfirmed)
        .unwrap();
    assert_eq!(
        json_val(&in_set_after),
        json_val(
            &fallback
                .calendar_changes_in_set_after("set-a", id_unconfirmed)
                .unwrap()
        )
    );
    // Both rej_rev_c1 (rejected reversal whose SQL reverses column was cleared to NULL)
    // and rev_c1 are excluded; set-b rows are excluded.
    let in_set_after_ids: Vec<i64> = in_set_after.iter().map(|c| c.id).collect();
    assert_eq!(in_set_after_ids, vec![id_rej, id_c1, id_c2]);

    let latest = store.latest_calendar_create("cal-1", "ev-dup").unwrap();
    assert_eq!(
        json_val(&latest),
        json_val(&fallback.latest_calendar_create("cal-1", "ev-dup").unwrap())
    );
    assert_eq!(latest.unwrap().id, id_c2);
    let latest_miss = store
        .latest_calendar_create("cal-1", "nonexistent")
        .unwrap();
    assert_eq!(
        json_val(&latest_miss),
        json_val(
            &fallback
                .latest_calendar_create("cal-1", "nonexistent")
                .unwrap()
        )
    );
    assert!(latest_miss.is_none());

    let query_ids = [id_c2, id_interrupted, id_c2, 999_999];
    let by_ids = store.calendar_changes_by_ids(&query_ids).unwrap();
    assert_eq!(
        json_val(&by_ids),
        json_val(&fallback.calendar_changes_by_ids(&query_ids).unwrap())
    );
    assert_eq!(
        by_ids.iter().map(|c| c.id).collect::<Vec<_>>(),
        vec![id_interrupted, id_c2]
    );
    assert_eq!(
        json_val(&store.calendar_changes_by_ids(&[]).unwrap()),
        json_val(&fallback.calendar_changes_by_ids(&[]).unwrap())
    );
    assert!(store.calendar_changes_by_ids(&[]).unwrap().is_empty());

    let transfers = store.transfer_calendar_changes().unwrap();
    assert_eq!(
        json_val(&transfers),
        json_val(&fallback.transfer_calendar_changes().unwrap())
    );
    assert_eq!(
        transfers.iter().map(|c| c.id).collect::<Vec<_>>(),
        vec![id_todo_create]
    );

    let step_query = [id_todo_create, id_c1, 999_999];
    let committed = store.committed_matter_step_ids(&step_query).unwrap();
    assert_eq!(
        committed,
        fallback.committed_matter_step_ids(&step_query).unwrap()
    );
    assert_eq!(
        committed,
        std::collections::BTreeSet::from([id_todo_create])
    );
    assert_eq!(
        store.committed_matter_step_ids(&[]).unwrap(),
        fallback.committed_matter_step_ids(&[]).unwrap()
    );

    let rev_ids_query = [id_c1, id_c2, id_todo_create];
    let reversed = store.reversed_calendar_change_ids(&rev_ids_query).unwrap();
    assert_eq!(
        reversed,
        fallback
            .reversed_calendar_change_ids(&rev_ids_query)
            .unwrap()
    );
    assert_eq!(reversed, std::collections::BTreeSet::from([id_c1]));
    assert_eq!(
        store.reversed_calendar_change_ids(&[]).unwrap(),
        fallback.reversed_calendar_change_ids(&[]).unwrap()
    );

    // Empty revisions query
    let history_empty = store.matter_history_calendar_changes(&[]).unwrap();
    assert_eq!(
        json_val(&history_empty),
        json_val(&fallback.matter_history_calendar_changes(&[]).unwrap())
    );
    assert_eq!(
        history_empty.iter().map(|c| c.id).collect::<Vec<_>>(),
        vec![id_interrupted, id_queued, id_unconfirmed, id_todo_create]
    );

    // Small revisions query exercising (uid, revision) cross-product, calendar, and id filtering
    let rev_query = vec![
        TodoRevision {
            uid: "todo-1".into(),
            calendar: "todo-cal".into(),
            id: "t-obj-1".into(),
            revision: "tr2".into(),
        },
        TodoRevision {
            uid: "todo-2".into(),
            calendar: "todo-cal".into(),
            id: "t-obj-2".into(),
            revision: "tr3".into(),
        },
    ];
    let matter_history = store.matter_history_calendar_changes(&rev_query).unwrap();
    assert_eq!(
        json_val(&matter_history),
        json_val(
            &fallback
                .matter_history_calendar_changes(&rev_query)
                .unwrap()
        )
    );
    assert_eq!(
        matter_history.iter().map(|c| c.id).collect::<Vec<_>>(),
        vec![
            id_interrupted,
            id_queued,
            id_unconfirmed,
            id_todo_create,
            id_todo_update,
            id_todo_update_2,
        ]
    );

    // Large revisions query (> 200 items) exercising the private applied_todo_updates chunk path
    let mut large_revisions = rev_query;
    for idx in 3..=204 {
        large_revisions.push(TodoRevision {
            uid: format!("todo-{idx}"),
            calendar: "todo-cal".into(),
            id: format!("t-obj-{idx}"),
            revision: format!("tr{idx}"),
        });
    }
    large_revisions.push(TodoRevision {
        uid: "todo-205".into(),
        calendar: "todo-cal".into(),
        id: "t-obj-205".into(),
        revision: "tr205".into(),
    });
    large_revisions.push(TodoRevision {
        uid: "todo-206".into(),
        calendar: "todo-cal".into(),
        id: "t-obj-206".into(),
        revision: "tr206".into(),
    });
    assert!(large_revisions.len() > 200);
    let matter_history_large = store
        .matter_history_calendar_changes(&large_revisions)
        .unwrap();
    assert_eq!(
        json_val(&matter_history_large),
        json_val(
            &fallback
                .matter_history_calendar_changes(&large_revisions)
                .unwrap()
        )
    );
    assert_eq!(
        matter_history_large
            .iter()
            .map(|c| c.id)
            .collect::<Vec<_>>(),
        vec![
            id_interrupted,
            id_queued,
            id_unconfirmed,
            id_todo_create,
            id_todo_update,
            id_todo_update_2,
            id_overflow_match,
        ]
    );
}

#[test]
#[ignore = "manual filtered-calendar micro-benchmark"]
fn benchmark_filtered_calendar_queries_on_large_history() {
    use stagecoach_types::calendar::*;
    use std::time::Instant;

    let store = SqliteStore::in_memory().unwrap();
    let pad = "X".repeat(2_048);
    let make_event = |uid: &str, id: &str, cal: &str, rev: &str, comp: Component| Event {
        id: id.into(),
        uid: uid.into(),
        recurrence_id: None,
        recurring: false,
        component: comp,
        timezone: Some("UTC".into()),
        organizer: None,
        sequence: 0,
        status: None,
        transparency: None,
        calendar: cal.into(),
        title: format!("Item {uid}"),
        start: (comp == Component::Event)
            .then(|| EventTime::DateTime("2026-11-15T01:00:00Z".into())),
        end: (comp == Component::Event).then(|| EventTime::DateTime("2026-11-15T02:00:00Z".into())),
        due: None,
        completed: None,
        priority: None,
        location: None,
        description: Some(pad.clone()),
        attendees: vec![],
        recurrence: None,
        revision: Some(rev.into()),
        source: None,
        busy: comp == Component::Event,
    };

    // Seed 2,000 historical applied VEVENT calendar_changes rows in one transaction.
    let target_set_base_id: i64;
    let target_step_ids: Vec<i64>;
    let active_revisions: Vec<TodoRevision>;
    {
        let mut db = store.db().unwrap();
        let tx = super::write_transaction(&mut db).unwrap();
        let mut seq = 1_i64;
        for i in 0..2_000_i64 {
            let uid = format!("hist-event-{i}");
            let ev = make_event(
                &uid,
                &format!("obj-{i}"),
                "cal-events",
                &format!("r-{i}"),
                Component::Event,
            );
            let change = CalendarChange {
                matter_edit: false,
                matter_origin: None,
                transfer_matter: None,
                restore_origin: None,
                at: Some(1_000 + i),
                set_id: Some(format!("hist-set-{}", i / 5)),
                id: i + 1,
                calendar: "cal-events".into(),
                operation: "create".into(),
                before: None,
                proposed: Some(CalendarSnapshot {
                    event: ev.clone(),
                    source: format!("BEGIN:VCALENDAR\r\nDESCRIPTION:{pad}\r\nEND:VCALENDAR\r\n"),
                }),
                mutation: Some(CalendarMutation::Applied {
                    object_id: format!("obj-{i}"),
                    event: Some(ev),
                }),
                undo: None,
                reverses: None,
                undone_by: None,
                rejected: false,
            };
            let body = super::encode(&change).unwrap();
            tx.execute(
                "INSERT INTO calendar_changes(id, body, finished, reverses, set_id, at, seq)
                 VALUES(?1, ?2, 1, NULL, ?3, ?4, ?5)",
                rusqlite::params![change.id, body, change.set_id, 1_000 + i, seq],
            )
            .unwrap();
            seq += 1;
        }
        // Seed 20 active todo creates + applied updates for matter census & undo correction.
        let mut revs = Vec::new();
        let mut steps = Vec::new();
        let mut next_id = 2_001_i64;
        for m in 0..20_i64 {
            let uid = format!("stagecoach-matter-{m}");
            let obj_id = format!("todo-obj-{m}");
            let rev1 = format!("todo-r1-{m}");
            let rev2 = format!("todo-r2-{m}");
            let todo_v1 = make_event(&uid, &obj_id, "cal-todo", &rev1, Component::Todo);
            let todo_v2 = make_event(&uid, &obj_id, "cal-todo", &rev2, Component::Todo);
            let create = CalendarChange {
                matter_edit: true,
                matter_origin: None,
                transfer_matter: None,
                restore_origin: None,
                at: Some(5_000 + m),
                set_id: Some(format!("matter-set-{m}")),
                id: next_id,
                calendar: "cal-todo".into(),
                operation: "create".into(),
                before: None,
                proposed: Some(CalendarSnapshot {
                    event: todo_v1.clone(),
                    source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
                }),
                mutation: Some(CalendarMutation::Applied {
                    object_id: obj_id.clone(),
                    event: Some(todo_v1.clone()),
                }),
                undo: None,
                reverses: None,
                undone_by: None,
                rejected: false,
            };
            tx.execute(
                "INSERT INTO calendar_changes(id, body, finished, reverses, set_id, at, seq)
                 VALUES(?1, ?2, 1, NULL, ?3, ?4, ?5)",
                rusqlite::params![
                    create.id,
                    super::encode(&create).unwrap(),
                    create.set_id,
                    5_000 + m,
                    seq
                ],
            )
            .unwrap();
            next_id += 1;
            seq += 1;

            let update = CalendarChange {
                matter_edit: true,
                matter_origin: None,
                transfer_matter: None,
                restore_origin: None,
                at: Some(6_000 + m),
                set_id: Some(format!("matter-set-{m}")),
                id: next_id,
                calendar: "cal-todo".into(),
                operation: "update".into(),
                before: Some(CalendarSnapshot {
                    event: todo_v1,
                    source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
                }),
                proposed: Some(CalendarSnapshot {
                    event: todo_v2.clone(),
                    source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
                }),
                mutation: Some(CalendarMutation::Applied {
                    object_id: obj_id.clone(),
                    event: Some(todo_v2),
                }),
                undo: None,
                reverses: None,
                undone_by: None,
                rejected: false,
            };
            tx.execute(
                "INSERT INTO calendar_changes(id, body, finished, reverses, set_id, at, seq)
                 VALUES(?1, ?2, 1, NULL, ?3, ?4, ?5)",
                rusqlite::params![
                    update.id,
                    super::encode(&update).unwrap(),
                    update.set_id,
                    6_000 + m,
                    seq
                ],
            )
            .unwrap();
            if m == 0 {
                steps.push(create.id);
                steps.push(update.id);
            }
            revs.push(TodoRevision {
                uid,
                calendar: "cal-todo".into(),
                id: obj_id,
                revision: rev2,
            });
            next_id += 1;
            seq += 1;
        }
        target_set_base_id = 1_995;
        target_step_ids = steps;
        active_revisions = revs;
        tx.execute("UPDATE change_seq SET next = ?1 WHERE slot = 0", [seq])
            .unwrap();
        tx.commit().unwrap();
    }

    let p95 = |mut samples: Vec<u128>| -> u128 {
        samples.sort_unstable();
        samples[(samples.len() * 95 / 100).min(samples.len() - 1)]
    };
    let iters = 20;

    // Baseline: unfiltered calendar_changes() (used by all 5 workflows before this change)
    let mut full_times = Vec::with_capacity(iters);
    let mut full_rows = 0;
    for _ in 0..iters {
        let t = Instant::now();
        full_rows = store.calendar_changes().unwrap().len();
        full_times.push(t.elapsed().as_micros());
    }
    assert_eq!(full_rows, 2_040);

    // 1. Calendar write (prepare -> pending_calendar_changes)
    let mut prepare_times = Vec::with_capacity(iters);
    let mut prepare_rows = 0;
    for _ in 0..iters {
        let t = Instant::now();
        prepare_rows = store.pending_calendar_changes().unwrap().len();
        prepare_times.push(t.elapsed().as_micros());
    }
    assert_eq!(prepare_rows, 0);

    // 2. Undo restored_target (calendar_changes_in_set_after using calendar_set index)
    let mut restored_times = Vec::with_capacity(iters);
    let mut restored_rows = 0;
    for _ in 0..iters {
        let t = Instant::now();
        restored_rows = store
            .calendar_changes_in_set_after("hist-set-399", target_set_base_id)
            .unwrap()
            .len();
        restored_times.push(t.elapsed().as_micros());
    }
    assert_eq!(restored_rows, 5);

    // 3a. Event intake hit (EventIntake::already_recorded -> latest_calendar_create)
    let mut intake_hit_times = Vec::with_capacity(iters);
    let mut intake_hit_rows = 0;
    for _ in 0..iters {
        let t = Instant::now();
        intake_hit_rows = usize::from(
            store
                .latest_calendar_create("cal-events", "hist-event-1999")
                .unwrap()
                .is_some(),
        );
        intake_hit_times.push(t.elapsed().as_micros());
    }
    assert_eq!(intake_hit_rows, 1);

    // 3b. Event intake miss (normal path for new mail events)
    let mut intake_miss_times = Vec::with_capacity(iters);
    let mut intake_miss_rows = 0;
    for _ in 0..iters {
        let t = Instant::now();
        intake_miss_rows = usize::from(
            store
                .latest_calendar_create("cal-events", "hist-event-missing")
                .unwrap()
                .is_some(),
        );
        intake_miss_times.push(t.elapsed().as_micros());
    }
    assert_eq!(intake_miss_rows, 0);

    // 4. Matter census (History::read single-scan filtered query)
    let mut census_times = Vec::with_capacity(iters);
    let mut census_rows = 0;
    for _ in 0..iters {
        let t = Instant::now();
        census_rows = store
            .matter_history_calendar_changes(&active_revisions)
            .unwrap()
            .len();
        let _rev = store.reversed_calendar_change_ids(&[]).unwrap();
        census_times.push(t.elapsed().as_micros());
    }
    assert_eq!(census_rows, 40);

    // 5. Completion check (History::transfer_copies -> transfer_calendar_changes)
    let mut completion_times = Vec::with_capacity(iters);
    let mut completion_rows = 0;
    for _ in 0..iters {
        let t = Instant::now();
        completion_rows = store.transfer_calendar_changes().unwrap().len();
        completion_times.push(t.elapsed().as_micros());
    }
    assert_eq!(completion_rows, 0);

    // 6. Undo correction (correct_run / calendar_steps -> calendar_changes_by_ids)
    let mut correction_times = Vec::with_capacity(iters);
    let mut correction_rows = 0;
    for _ in 0..iters {
        let t = Instant::now();
        correction_rows = store
            .calendar_changes_by_ids(&target_step_ids)
            .unwrap()
            .len();
        correction_times.push(t.elapsed().as_micros());
    }
    assert_eq!(correction_rows, 2);

    eprintln!(
        "calendar_changes benchmark (2,040 rows, p95 us):\n\
         - baseline calendar_changes(): p95={}us, decoded={full_rows}\n\
         - prepare (pending_calendar_changes): p95={}us, decoded={prepare_rows}\n\
         - restored_target (in_set_after): p95={}us, decoded={restored_rows}\n\
         - event_intake hit (latest_calendar_create): p95={}us, decoded={intake_hit_rows}\n\
         - event_intake miss (latest_calendar_create): p95={}us, decoded={intake_miss_rows}\n\
         - matter_census (scoped History::read): p95={}us, decoded={census_rows}\n\
         - completion_target (transfer_calendar_changes): p95={}us, decoded={completion_rows}\n\
         - undo_correction (calendar_changes_by_ids): p95={}us, decoded={correction_rows}",
        p95(full_times),
        p95(prepare_times),
        p95(restored_times),
        p95(intake_hit_times),
        p95(intake_miss_times),
        p95(census_times),
        p95(completion_times),
        p95(correction_times),
    );
}

#[test]
fn unscoped_changes_and_recent_set_summaries_use_indexes_and_upgrade_v2() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seq-indexes-v2.sqlite");
    let store = SqliteStore::open(&path).unwrap();

    // Verify all 3-way merge scans use covering sequence indexes with no temp B-tree sort.
    let move_seq_plan = query_plan(&store, super::RECENT_MOVE_SETS_SQL, []).join("\n");
    assert!(
        move_seq_plan.contains("COVERING INDEX move_seq"),
        "expected covering move_seq index:\n{move_seq_plan}"
    );
    assert!(
        !move_seq_plan.contains("USE TEMP B-TREE"),
        "unexpected temp B-tree sort on move_seq:\n{move_seq_plan}"
    );

    let cal_seq_plan = query_plan(&store, super::RECENT_CALENDAR_SETS_SQL, []).join("\n");
    assert!(
        cal_seq_plan.contains("COVERING INDEX calendar_seq"),
        "expected covering calendar_seq index:\n{cal_seq_plan}"
    );
    assert!(
        !cal_seq_plan.contains("USE TEMP B-TREE"),
        "unexpected temp B-tree sort on calendar_seq:\n{cal_seq_plan}"
    );

    let outbox_seq_plan = query_plan(
        &store,
        super::RECENT_OUTBOX_SETS_SQL,
        rusqlite::params!["owner"],
    )
    .join("\n");
    assert!(
        outbox_seq_plan.contains("COVERING INDEX outbox_subject_seq"),
        "expected covering outbox_subject_seq index:\n{outbox_seq_plan}"
    );
    assert!(
        !outbox_seq_plan.contains("USE TEMP B-TREE"),
        "unexpected temp B-tree sort on outbox_subject_seq:\n{outbox_seq_plan}"
    );

    // Verify unscoped pending outbox lookup uses outbox_subject_pending and closed_sets PK index.
    let pending_plan = query_plan(
        &store,
        super::UNSCOPED_PENDING_OUTBOX_SQL,
        rusqlite::params!["owner"],
    )
    .join("\n");
    assert!(
        pending_plan.contains("USING INDEX outbox_subject_pending"),
        "expected outbox_subject_pending index:\n{pending_plan}"
    );
    assert!(
        !pending_plan.contains("SCAN o"),
        "unexpected full table scan on outbox:\n{pending_plan}"
    );

    // Verify per-set summary queries use existing set indexes without full table scans.
    let meta_plan = query_plan(
        &store,
        super::RECENT_SET_META_SQL,
        rusqlite::params!["set-1", "owner"],
    )
    .join("\n");
    assert!(
        meta_plan.contains("USING INDEX move_set")
            && meta_plan.contains("USING INDEX calendar_set")
            && meta_plan.contains("USING INDEX outbox_set"),
        "expected set indexes in RECENT_SET_META_SQL:\n{meta_plan}"
    );
    assert!(
        !meta_plan.contains("SCAN moves")
            && !meta_plan.contains("SCAN calendar_changes")
            && !meta_plan.contains("SCAN outbox"),
        "unexpected full table scan in RECENT_SET_META_SQL:\n{meta_plan}"
    );

    let moves_plan = query_plan(
        &store,
        super::RECENT_SET_MOVES_SQL,
        rusqlite::params!["set-1"],
    )
    .join("\n");
    assert!(
        moves_plan.contains("USING INDEX move_set") && !moves_plan.contains("USE TEMP B-TREE"),
        "expected move_set index without sort:\n{moves_plan}"
    );

    let cal_plan = query_plan(
        &store,
        super::RECENT_SET_CALENDAR_SQL,
        rusqlite::params!["set-1"],
    )
    .join("\n");
    assert!(
        cal_plan.contains("USING INDEX calendar_set") && !cal_plan.contains("USE TEMP B-TREE"),
        "expected calendar_set index without sort:\n{cal_plan}"
    );

    let outbox_plan = query_plan(
        &store,
        super::RECENT_SET_LATEST_OUTBOX_SQL,
        rusqlite::params!["set-1", "owner"],
    )
    .join("\n");
    assert!(
        outbox_plan.contains("USING INDEX outbox_set") && !outbox_plan.contains("SCAN outbox"),
        "expected outbox_set index:\n{outbox_plan}"
    );

    // Seed one move and simulate a legacy v2 database before the 3 sequence indexes existed.
    let id = store
        .begin_move(
            MoveIntent {
                key: &MailKey("legacy@example.test".into()),
                from: INBOX,
                to: ARCHIVE,
                via: "mcp",
                at: 1_000,
                set_id: Some("legacy-set"),
                label: Some("Legacy"),
            },
            None,
        )
        .unwrap();
    store.finish_move(id, MoveState::Executed).unwrap();

    store
        .db()
        .unwrap()
        .execute_batch(
            "DROP INDEX move_seq;
             DROP INDEX calendar_seq;
             DROP INDEX outbox_subject_seq;",
        )
        .unwrap();
    drop(store);

    let has_index = |s: &SqliteStore, name: &str| -> bool {
        s.db()
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
                [name],
                |r| r.get(0),
            )
            .unwrap()
    };

    // Read-only open does not run DDL, yet unscoped changes and recent_set_summaries still work.
    let ro = SqliteStore::open_read_only(&path).unwrap();
    assert!(!has_index(&ro, "move_seq"));
    assert!(!has_index(&ro, "calendar_seq"));
    assert!(!has_index(&ro, "outbox_subject_seq"));
    assert_eq!(ro.changes(None, "owner").unwrap().len(), 1);
    let ro_summaries = ro.recent_set_summaries("owner").unwrap();
    assert_eq!(ro_summaries.len(), 1);
    assert_eq!(ro_summaries[0].set_id, "legacy-set");
    drop(ro);

    // Writable open upgrades in place while keeping user_version == 2.
    let rw = SqliteStore::open(&path).unwrap();
    assert!(has_index(&rw, "move_seq"));
    assert!(has_index(&rw, "calendar_seq"));
    assert!(has_index(&rw, "outbox_subject_seq"));
    let version: i64 = rw
        .db()
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 2);
}

#[test]
fn unscoped_changes_and_recent_set_summaries_match_fallback_and_edge_cases() {
    use stagecoach_types::calendar::*;

    use stagecoach_types::anyhow_free::Result as StoreResult;
    struct FallbackSummaryStore<'a>(&'a SqliteStore);
    impl Store for FallbackSummaryStore<'_> {
        fn changes(&self, set_id: Option<&str>, subject: &str) -> StoreResult<Vec<ChangeRecord>> {
            self.0.changes(set_id, subject)
        }
        fn set_is_closed(&self, set: &str) -> StoreResult<bool> {
            self.0.set_is_closed(set)
        }
        fn matter_deliveries(&self) -> StoreResult<Vec<matter::Delivery>> {
            unimplemented!()
        }
        fn claim_matter_delivery(&self, _: &str, _: &str) -> StoreResult<bool> {
            unimplemented!()
        }
        fn finish_matter_delivery(
            &self,
            _: &matter::Delivery,
            _: &str,
            _: &str,
        ) -> StoreResult<()> {
            unimplemented!()
        }
        fn publish_judgment(&self, _: &Verdict, _: Option<&Message>) -> StoreResult<()> {
            unimplemented!()
        }
        fn matter_mail_location(&self, _: &MailKey) -> StoreResult<Option<MoveRecord>> {
            unimplemented!()
        }
        fn matter_inputs(&self) -> StoreResult<Vec<MatterInput>> {
            unimplemented!()
        }
        fn sent_header(&self, _: &MailKey) -> StoreResult<Option<Message>> {
            unimplemented!()
        }
        fn cache_sent_header(&self, _: &Message) -> StoreResult<()> {
            unimplemented!()
        }
        fn has_sent_receipt(&self, _: &str, _: &MailKey) -> StoreResult<bool> {
            unimplemented!()
        }
        fn finish_matter_mail(&self, _: &MailKey) -> StoreResult<()> {
            unimplemented!()
        }
        fn commit_matter_changes(
            &self,
            _: &str,
            _: Option<&matter::Record>,
            _: &CalendarChange,
            _: &[i64],
        ) -> StoreResult<CalendarChange> {
            unimplemented!()
        }
        fn matters(&self) -> StoreResult<Vec<matter::Record>> {
            unimplemented!()
        }
        fn matter_census(&self) -> StoreResult<matter::MatterCensus> {
            unimplemented!()
        }
        fn publish_matter_census(
            &self,
            _: &[matter::Record],
            _: &std::collections::BTreeSet<String>,
        ) -> StoreResult<()> {
            unimplemented!()
        }
        fn close_set(&self, _: &str, _: &str, _: i64) -> StoreResult<()> {
            unimplemented!()
        }
        fn insert_outbox(&self, _: &OutboxRecord) -> StoreResult<()> {
            unimplemented!()
        }
        fn replace_pending_mail(
            &self,
            _: &str,
            _: &[u8],
            _: i64,
            _: &OutboxRecord,
        ) -> StoreResult<()> {
            unimplemented!()
        }
        fn outbox(&self, _: &str) -> StoreResult<Option<OutboxRecord>> {
            unimplemented!()
        }
        fn list_outbox(&self, _: Option<&str>, _: &str) -> StoreResult<Vec<OutboxRecord>> {
            unimplemented!()
        }
        fn claim_outbox(
            &self,
            _: &str,
            _: &str,
            _: &[u8],
            _: i64,
            _: OutboxState,
        ) -> StoreResult<bool> {
            unimplemented!()
        }
        fn finish_outbox(
            &self,
            _: &str,
            _: OutboxState,
            _: OutboxState,
            _: Option<&str>,
            _: Option<&str>,
        ) -> StoreResult<()> {
            unimplemented!()
        }
        fn begin_calendar(&self, _: &CalendarChange) -> StoreResult<i64> {
            unimplemented!()
        }
        fn finish_calendar(&self, _: &CalendarChange) -> StoreResult<()> {
            unimplemented!()
        }
        fn confirm_matter_step(&self, _: &CalendarChange) -> StoreResult<()> {
            unimplemented!()
        }
        fn calendar_change(&self, _: i64) -> StoreResult<Option<CalendarChange>> {
            unimplemented!()
        }
        fn calendar_changes(&self) -> StoreResult<Vec<CalendarChange>> {
            unimplemented!()
        }
        fn get_setting(&self, _: &str) -> StoreResult<Option<String>> {
            unimplemented!()
        }
        fn put_setting(&self, _: &str, _: &str) -> StoreResult<()> {
            unimplemented!()
        }
        fn verdict(&self, _: &MailKey) -> StoreResult<Option<Verdict>> {
            unimplemented!()
        }
        fn put_verdict(&self, _: &Verdict) -> StoreResult<()> {
            unimplemented!()
        }
        fn unjudgeable(&self) -> StoreResult<Vec<Verdict>> {
            unimplemented!()
        }
        fn begin_move(&self, _: MoveIntent<'_>, _: Option<i64>) -> StoreResult<i64> {
            unimplemented!()
        }
        fn finish_move(&self, _: i64, _: MoveState) -> StoreResult<()> {
            unimplemented!()
        }
        fn record_rejected(&self, _: MoveIntent<'_>) -> StoreResult<i64> {
            unimplemented!()
        }
        fn open_intents(&self) -> StoreResult<Vec<MoveRecord>> {
            unimplemented!()
        }
        fn get_move(&self, _: i64) -> StoreResult<Option<MoveRecord>> {
            unimplemented!()
        }
        fn last_move(&self, _: &MailKey) -> StoreResult<Option<MoveRecord>> {
            unimplemented!()
        }
        fn recent_moves(&self, _: usize) -> StoreResult<Vec<MoveRecord>> {
            unimplemented!()
        }
        fn set_hands_off(&self, _: &MailKey, _: i64) -> StoreResult<()> {
            unimplemented!()
        }
        fn is_hands_off(&self, _: &MailKey) -> StoreResult<bool> {
            unimplemented!()
        }
        fn recent_corrections(&self, _: usize) -> StoreResult<Vec<Correction>> {
            unimplemented!()
        }
        fn mem_lock(&self) -> StoreResult<Box<dyn Send>> {
            unimplemented!()
        }
        fn lock(&self) -> StoreResult<Box<dyn Send>> {
            unimplemented!()
        }
    }

    let store = SqliteStore::in_memory().unwrap();
    let far_future = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 3_600;
    let far_past = 100;

    // 1. Old pending outbox row in an open set (will fall outside top 20 recent sets, but must
    //    still be returned by unscoped changes(None, "owner")).
    store
        .insert_outbox(&OutboxRecord {
            id: "old-open-pending".into(),
            set_id: "set-00-old-pending".into(),
            subject: "owner".into(),
            kind: OutboxKind::Send,
            state: OutboxState::Pending,
            payload: r#"{"action":{"Mail":{"to":"a@b","subject":"Old","body":"hi"}},"token":"t"}"#
                .into(),
            backend_id: None,
            token_hash: None,
            expires: far_future,
            result: None,
            at: 100,
        })
        .unwrap();
    // 2. Old pending outbox row in a closed set (must NOT appear in unscoped changes).
    store
        .insert_outbox(&OutboxRecord {
            id: "old-closed-pending".into(),
            set_id: "set-00-old-closed".into(),
            subject: "owner".into(),
            kind: OutboxKind::Send,
            state: OutboxState::Pending,
            payload: "{}".into(),
            backend_id: None,
            token_hash: None,
            expires: far_future,
            result: None,
            at: 101,
        })
        .unwrap();
    store.close_set("set-00-old-closed", "owner", 102).unwrap();

    // 3. Seed 18 normal sets (some with >20 rows so a single large set cannot push older sets out
    //    of the top 20 distinct set_id list).
    for s in 1..=18 {
        let set_id = format!("set-{s:02}");
        let count = if s == 10 { 25 } else { 1 };
        for j in 0..count {
            let mid = store
                .begin_move(
                    MoveIntent {
                        key: &MailKey(format!("m-{s}-{j}@example.test")),
                        from: INBOX,
                        to: ARCHIVE,
                        via: "mcp",
                        at: 200 + s * 10 + j,
                        set_id: Some(&set_id),
                        label: Some("Subject — Sender"),
                    },
                    None,
                )
                .unwrap();
            store.finish_move(mid, MoveState::Executed).unwrap();
        }
    }

    // 4. Calendar set with claimed matter_edit + matter undo step, plus null body.at fallback.
    let make_event = |uid: &str, title: &str, comp: Component| Event {
        id: format!("obj-{uid}"),
        uid: uid.into(),
        recurrence_id: None,
        recurring: false,
        component: comp,
        timezone: Some("UTC".into()),
        organizer: None,
        sequence: 0,
        status: None,
        transparency: None,
        calendar: "Tasks".into(),
        title: title.into(),
        start: None,
        end: None,
        due: None,
        completed: None,
        priority: None,
        location: None,
        description: None,
        attendees: vec![],
        recurrence: None,
        revision: Some("rev-1".into()),
        source: None,
        busy: false,
    };
    let mut step = CalendarChange {
        matter_edit: true,
        matter_origin: None,
        transfer_matter: None,
        restore_origin: None,
        at: None,
        set_id: Some("set-19-matter".into()),
        id: 0,
        calendar: "Tasks".into(),
        operation: "create".into(),
        before: None,
        proposed: Some(CalendarSnapshot {
            event: make_event("todo-1", "Hidden step", Component::Todo),
            source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
        }),
        mutation: None,
        undo: None,
        reverses: None,
        undone_by: None,
        rejected: false,
    };
    let step_id = store.begin_calendar(&step).unwrap();
    step.id = step_id;
    step.mutation = Some(CalendarMutation::Applied {
        object_id: "obj-todo-1".into(),
        event: Some(make_event("todo-1", "Hidden step", Component::Todo)),
    });
    store.finish_calendar(&step).unwrap();

    let mut matter_row = CalendarChange {
        matter_edit: false,
        matter_origin: None,
        transfer_matter: None,
        restore_origin: None,
        at: Some(900),
        set_id: Some("set-19-matter".into()),
        id: 0,
        calendar: "Tasks".into(),
        operation: "matter".into(),
        before: None,
        proposed: Some(CalendarSnapshot {
            event: make_event("todo-1", "Visible matter", Component::Todo),
            source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
        }),
        mutation: None,
        undo: None,
        reverses: None,
        undone_by: None,
        rejected: false,
    };
    let matter_id = store.begin_calendar(&matter_row).unwrap();
    matter_row.id = matter_id;
    matter_row.mutation = Some(CalendarMutation::Applied {
        object_id: "obj-todo-1".into(),
        event: Some(make_event("todo-1", "Visible matter", Component::Todo)),
    });
    matter_row.undo = Some(CalendarUndo::Matter {
        uid: "todo-1".into(),
        version: "1".into(),
        steps: vec![step_id],
        previous: None,
    });
    store.finish_calendar(&matter_row).unwrap();

    // 5. Outbox-only set with multiple rows (newest wins) + stranger row with higher `at` and `seq`
    //    that must never leak into owner's recent sets or MAX(at).
    store
        .insert_outbox(&OutboxRecord {
            id: "o-older".into(),
            set_id: "set-20-outbox".into(),
            subject: "owner".into(),
            kind: OutboxKind::Draft,
            state: OutboxState::Saved,
            payload: r#"{"to":"a@b","subject":"Older","body":"1"}"#.into(),
            backend_id: None,
            token_hash: None,
            expires: far_past,
            result: None,
            at: 950,
        })
        .unwrap();
    store
        .insert_outbox(&OutboxRecord {
            id: "o-newer".into(),
            set_id: "set-20-outbox".into(),
            subject: "owner".into(),
            kind: OutboxKind::Send,
            state: OutboxState::Pending,
            payload: r#"{"action":{"Mail":{"to":"a@b","subject":"Newer","body":"2"}},"token":"t"}"#
                .into(),
            backend_id: None,
            token_hash: None,
            expires: far_future,
            result: None,
            at: 960,
        })
        .unwrap();
    store
        .insert_outbox(&OutboxRecord {
            id: "o-stranger-same-set".into(),
            set_id: "set-20-outbox".into(),
            subject: "stranger".into(),
            kind: OutboxKind::Send,
            state: OutboxState::Pending,
            payload: "{}".into(),
            backend_id: None,
            token_hash: None,
            expires: far_future,
            result: None,
            at: 9_999,
        })
        .unwrap();
    store
        .insert_outbox(&OutboxRecord {
            id: "o-stranger-only".into(),
            set_id: "set-99-stranger-only".into(),
            subject: "stranger".into(),
            kind: OutboxKind::Send,
            state: OutboxState::Pending,
            payload: "{}".into(),
            backend_id: None,
            token_hash: None,
            expires: far_future,
            result: None,
            at: 9_999,
        })
        .unwrap();

    // 6. Tie-break on shared `seq`: insert two moves and one outbox row at the exact same `seq`.
    {
        let mut db = store.db().unwrap();
        let tx = super::write_transaction(&mut db).unwrap();
        let executed = super::encode(&MoveState::Executed).unwrap();
        tx.execute(
            "INSERT INTO moves(key,source,destination,via,state,at,set_id,seq)
             VALUES('tie-a@test','Inbox','Archive','mcp',?1,1000,'set-tie-a',50000)",
            rusqlite::params![executed],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO moves(key,source,destination,via,state,at,set_id,seq)
             VALUES('tie-c@test','Inbox','Archive','mcp',?1,1000,'set-tie-c',50000)",
            rusqlite::params![executed],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO outbox(id,set_id,subject,kind,state,payload,expires,at,seq)
             VALUES('tie-b-outbox','set-tie-b','owner','draft','saved','{}',0,1000,50000)",
            [],
        )
        .unwrap();
        tx.commit().unwrap();
    }

    // Verify exact parity between SqliteStore::recent_set_summaries and default fallback.
    let direct = store.recent_set_summaries("owner").unwrap();
    let fallback = FallbackSummaryStore(&store)
        .recent_set_summaries("owner")
        .unwrap();
    assert_eq!(direct, fallback);
    assert_eq!(direct.len(), 20);

    // Top 3 must be the tied sets in exact `set_id DESC` order.
    assert_eq!(
        direct
            .iter()
            .take(3)
            .map(|s| s.set_id.as_str())
            .collect::<Vec<_>>(),
        vec!["set-tie-c", "set-tie-b", "set-tie-a"]
    );
    // Stranger-only set never leaks into owner's summaries, and stranger's `at` does not affect set-20-outbox.
    assert!(direct.iter().all(|s| s.set_id != "set-99-stranger-only"));
    let outbox_summary = direct.iter().find(|s| s.set_id == "set-20-outbox").unwrap();
    assert_eq!(outbox_summary.at, Some(960));
    match &outbox_summary.label_data {
        RecentSetLabelData::Outbox(o) => {
            assert_eq!(o.kind, OutboxKind::Send);
            assert_eq!(o.state, OutboxState::Pending);
        }
        other => panic!("expected newest outbox row, got {other:?}"),
    }
    // Claimed matter_edit step was hidden, leaving only the single visible matter row.
    let matter_summary = direct.iter().find(|s| s.set_id == "set-19-matter").unwrap();
    match &matter_summary.label_data {
        RecentSetLabelData::Calendar(rows) => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].title, "Visible matter");
            assert!(rows[0].is_todo);
        }
        other => panic!("expected 1 visible calendar row, got {other:?}"),
    }

    // Verify unscoped changes(None, "owner") includes old-open-pending without duplicating o-newer,
    // excludes old-closed-pending and stranger rows, and preserves >20-row set-10.
    let unscoped = store.changes(None, "owner").unwrap();
    let outbox_ids: Vec<&str> = unscoped
        .iter()
        .filter_map(|r| match r {
            ChangeRecord::Outbox(o) => Some(o.id.as_str()),
            _ => None,
        })
        .collect();
    assert!(outbox_ids.contains(&"old-open-pending"));
    assert!(!outbox_ids.contains(&"old-closed-pending"));
    assert!(!outbox_ids.contains(&"o-stranger-same-set"));
    assert!(!outbox_ids.contains(&"o-stranger-only"));
    assert_eq!(
        outbox_ids.iter().filter(|&&id| id == "o-newer").count(),
        1,
        "pending row inside recent 20 sets must not be duplicated"
    );
    let set_10_moves = unscoped
        .iter()
        .filter(|r| matches!(r, ChangeRecord::Move(m) if m.set_id.as_deref() == Some("set-10")))
        .count();
    assert_eq!(set_10_moves, 25);
}

#[test]
#[ignore = "manual 50k-row unscoped changes and summary scaling benchmark"]
fn unscoped_changes_and_summaries_scale_at_50k_rows() {
    let store = SqliteStore::in_memory().unwrap();
    let payload = r#"{"action":{"Mail":{"to":"a@b","subject":"Status","body":"ok"}},"token":"t"}"#;

    {
        let mut db = store.db().unwrap();
        let tx = super::write_transaction(&mut db).unwrap();
        let executed = super::encode(&MoveState::Executed).unwrap();
        let cal_body = r#"{"id":1,"set_id":"cal","calendar":"Tasks","operation":"create","before":null,"proposed":{"event":{"id":"1","uid":"u","recurrence_id":null,"recurring":false,"component":"event","timezone":"UTC","organizer":null,"sequence":0,"status":null,"transparency":null,"calendar":"Tasks","title":"Sync","start":null,"end":null,"location":null,"description":null,"attendees":[],"recurrence":null,"revision":null,"busy":true},"source":"BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n"},"mutation":{"state":"applied","object_id":"1","event":null},"undo":null,"reverses":null,"undone_by":null,"rejected":false,"at":1000}"#;
        let mut seq = 1_i64;
        for i in 0..35_000_i64 {
            tx.execute(
                "INSERT INTO moves(key,source,destination,via,state,at,set_id,label,seq)
                 VALUES(?1,'Inbox','Archive','sync',?2,1000,?3,'Notice — Bot',?4)",
                rusqlite::params![
                    format!("m-{i}@example.test"),
                    executed,
                    format!("m-set-{}", i / 5),
                    seq
                ],
            )
            .unwrap();
            seq += 1;
        }
        for i in 0..10_000_i64 {
            tx.execute(
                "INSERT INTO calendar_changes(body,finished,set_id,at,seq)
                 VALUES(?1,1,?2,1000,?3)",
                rusqlite::params![cal_body, format!("c-set-{}", i / 2), seq],
            )
            .unwrap();
            seq += 1;
        }
        for i in 0..5_000_i64 {
            tx.execute(
                "INSERT INTO outbox(id,set_id,subject,kind,state,payload,expires,at,seq)
                 VALUES(?1,?2,'owner','send','confirmed',?3,1500,1000,?4)",
                rusqlite::params![format!("o-{i}"), format!("o-set-{i}"), payload, seq],
            )
            .unwrap();
            seq += 1;
        }
        tx.execute("UPDATE change_seq SET next=?1 WHERE slot=0", [seq])
            .unwrap();
        tx.commit().unwrap();
    }

    let median = |mut v: Vec<std::time::Duration>| {
        v.sort();
        v[v.len() / 2]
    };
    let mut changes_times = Vec::with_capacity(5);
    let mut summary_times = Vec::with_capacity(5);
    for _ in 0..5 {
        let t = std::time::Instant::now();
        let rows = store.changes(None, "owner").unwrap();
        changes_times.push(t.elapsed());
        assert_eq!(rows.len(), 20);

        let t = std::time::Instant::now();
        let summaries = store.recent_set_summaries("owner").unwrap();
        summary_times.push(t.elapsed());
        assert_eq!(summaries.len(), 20);
    }
    eprintln!(
        "50k-row benchmark (5-run median): changes(None)={:?}, recent_set_summaries={:?}",
        median(changes_times),
        median(summary_times),
    );
}

#[test]
fn targeted_matter_lookups_agree_with_the_census() {
    use serde_json::json;
    use stagecoach_types::anyhow_free::Result as StoreResult;
    use stagecoach_types::calendar::*;
    use stagecoach_types::matter::*;
    use std::collections::BTreeSet;

    let event = |uid: &str, calendar: &str, component: &str| -> Event {
        serde_json::from_value(json!({
            "id": "object.ics", "uid": uid, "recurring": false, "sequence": 0,
            "component": component, "calendar": calendar, "title": "Title",
            "attendees": [], "busy": false, "revision": "\"r1\""
        }))
        .unwrap()
    };
    let record = |uid: &str, calendar: &str, todo: Option<Event>, keys: Vec<MatterKey>| Record {
        matter: Matter {
            uid: uid.into(),
            title: "Title".into(),
            kind: MatterKind::UserAction,
            state: State::Open,
            keys,
            mails: vec![LinkedMail {
                key: MailKey(format!("mail-{uid}@example.test")),
                message_id: None,
                ask: None,
                sender_domain: None,
                sent_at: None,
            }],
        },
        calendar: calendar.into(),
        question: None,
        mem_pointer: None,
        cache: Cache {
            todo,
            ..Cache::default()
        },
    };
    let key = |kind: KeyKind, value: &str| MatterKey {
        kind,
        value: value.into(),
    };
    // A key belongs to one matter: the primary key keeps the first writer.
    let order = |value: &str| key(KeyKind::Order, value);
    let parent_key = || key(KeyKind::Mid, "parent@example.test");
    let store = SqliteStore::in_memory().unwrap();
    let scope = BTreeSet::from(["Tasks".to_owned(), "Waiting".to_owned()]);
    store
        .publish_matter_census(
            &[
                // Bound to the to-do that carries its own uid.
                record(
                    "step-1",
                    "Tasks",
                    Some(event("step-1", "Tasks", "todo")),
                    vec![order("111-111-111")],
                ),
                // A binding recovered by Stagecoach-ID: the matter keeps its uid while the
                // to-do has a new one, so a matter-uid lookup alone would miss it.
                record(
                    "matter-2",
                    "Waiting",
                    Some(event("step-2", "Waiting", "todo")),
                    vec![order("222-222-222"), parent_key()],
                ),
                // No snapshot yet: bound to its own uid.
                record("matter-3", "Tasks", None, vec![]),
            ],
            &scope,
        )
        .unwrap();

    let bound = |store: &dyn Store, todo_uid: &str| {
        let mut uids: Vec<String> = store
            .matters_for_todo(todo_uid)
            .unwrap()
            .into_iter()
            .map(|r| r.matter.uid)
            .collect();
        uids.sort();
        uids
    };
    assert_eq!(store.matter_calendars().unwrap(), scope);
    assert_eq!(
        store.matter_census().unwrap().records.len(),
        3,
        "the fixture is published"
    );
    for (todo_uid, expected) in [
        ("step-1", vec!["step-1"]),
        ("step-2", vec!["matter-2"]),
        ("matter-2", Vec::<&str>::new()),
        ("matter-3", vec!["matter-3"]),
        ("nobody", vec![]),
    ] {
        let census: Vec<String> = store
            .matter_census()
            .unwrap()
            .records
            .into_iter()
            .filter(|r| r.todo_uid() == todo_uid)
            .map(|r| r.matter.uid)
            .collect();
        let expected: Vec<String> = expected.into_iter().map(String::from).collect();
        assert_eq!(census, expected, "census for {todo_uid}");
        assert_eq!(bound(&store, todo_uid), expected, "targeted for {todo_uid}");
    }
    assert_eq!(
        store.matters_for_todo("step-2").unwrap()[0].matter.keys,
        vec![order("222-222-222"), parent_key()],
        "a full record, keys included"
    );
    assert_eq!(
        store
            .matter_for_mail(&MailKey("mail-matter-2@example.test".into()))
            .unwrap()
            .as_deref(),
        Some("matter-2")
    );
    assert_eq!(
        store
            .matter_for_mail(&MailKey("unlinked@example.test".into()))
            .unwrap(),
        None
    );
    let wanted = || [order("111-111-111"), order("222-222-222"), parent_key()];
    let mut found = store.matters_with_keys(&wanted()).unwrap();
    found.sort_by_key(|(uid, _)| uid.clone());
    assert_eq!(
        found,
        [
            ("matter-2".to_owned(), State::Open),
            ("step-1".to_owned(), State::Open)
        ]
    );
    assert!(store.matters_with_keys(&[]).unwrap().is_empty());

    // Only an applied, standing VTODO create verifies its to-do.
    let receipt = |operation: &str, event: &Event| CalendarChange {
        matter_edit: false,
        matter_origin: None,
        transfer_matter: None,
        restore_origin: None,
        at: None,
        set_id: None,
        id: 0,
        calendar: event.calendar.clone(),
        operation: operation.into(),
        before: None,
        proposed: Some(CalendarSnapshot {
            event: event.clone(),
            source: "BEGIN:VCALENDAR".into(),
        }),
        mutation: None,
        undo: None,
        reverses: None,
        undone_by: None,
        rejected: false,
    };
    let parent = event("stagecoach-mail-parent", "Tasks", "todo");
    let mut create = receipt("create", &parent);
    create.id = store.begin_calendar(&create).unwrap();
    let uid = || vec!["stagecoach-mail-parent".to_owned()];
    assert!(!store.has_verified_todo_create(&uid()).unwrap());
    create.undo = Some(CalendarUndo::Created {
        calendar: "Tasks".into(),
        id: "object.ics".into(),
        revision: "\"r1\"".into(),
    });
    create.mutation = Some(CalendarMutation::Applied {
        object_id: "object.ics".into(),
        event: Some(parent.clone()),
    });
    store.finish_calendar(&create).unwrap();
    assert!(store.has_verified_todo_create(&uid()).unwrap());
    assert!(!store.has_verified_todo_create(&[]).unwrap());
    let invite = event("stagecoach-mail-event-1", "Tasks", "event");
    let mut event_create = receipt("create", &invite);
    event_create.id = store.begin_calendar(&event_create).unwrap();
    event_create.mutation = Some(CalendarMutation::Applied {
        object_id: "invite.ics".into(),
        event: Some(invite),
    });
    store.finish_calendar(&event_create).unwrap();
    assert!(!store
        .has_verified_todo_create(&["stagecoach-mail-event-1".to_owned()])
        .unwrap());

    // The trait defaults, over a store that answers only the census-level questions.
    struct Fallback<'a>(&'a SqliteStore);
    macro_rules! unset {
        ($($signature:tt)*) => { fn $($signature)* { unimplemented!() } };
    }
    impl Store for Fallback<'_> {
        fn matters(&self) -> StoreResult<Vec<matter::Record>> {
            self.0.matters()
        }
        fn matter_census(&self) -> StoreResult<matter::MatterCensus> {
            self.0.matter_census()
        }
        fn calendar_changes(&self) -> StoreResult<Vec<CalendarChange>> {
            self.0.calendar_changes()
        }
        unset!(calendar_change(&self, _: i64) -> StoreResult<Option<CalendarChange>>);
        unset!(matter_deliveries(&self) -> StoreResult<Vec<matter::Delivery>>);
        unset!(claim_matter_delivery(&self, _: &str, _: &str) -> StoreResult<bool>);
        unset!(
            finish_matter_delivery(
                &self,
                _: &matter::Delivery,
                _: &str,
                _: &str,
            ) -> StoreResult<()>
        );
        unset!(publish_judgment(&self, _: &Verdict, _: Option<&Message>) -> StoreResult<()>);
        unset!(matter_mail_location(&self, _: &MailKey) -> StoreResult<Option<MoveRecord>>);
        unset!(matter_inputs(&self) -> StoreResult<Vec<MatterInput>>);
        unset!(sent_header(&self, _: &MailKey) -> StoreResult<Option<Message>>);
        unset!(cache_sent_header(&self, _: &Message) -> StoreResult<()>);
        unset!(has_sent_receipt(&self, _: &str, _: &MailKey) -> StoreResult<bool>);
        unset!(finish_matter_mail(&self, _: &MailKey) -> StoreResult<()>);
        unset!(
            commit_matter_changes(
                &self,
                _: &str,
                _: Option<&matter::Record>,
                _: &CalendarChange,
                _: &[i64],
            ) -> StoreResult<CalendarChange>
        );
        unset!(
            publish_matter_census(
                &self,
                _: &[matter::Record],
                _: &BTreeSet<String>,
            ) -> StoreResult<()>
        );
        unset!(changes(&self, _: Option<&str>, _: &str) -> StoreResult<Vec<ChangeRecord>>);
        unset!(close_set(&self, _: &str, _: &str, _: i64) -> StoreResult<()>);
        unset!(set_is_closed(&self, _: &str) -> StoreResult<bool>);
        unset!(insert_outbox(&self, _: &OutboxRecord) -> StoreResult<()>);
        unset!(
            replace_pending_mail(
                &self,
                _: &str,
                _: &[u8],
                _: i64,
                _: &OutboxRecord,
            ) -> StoreResult<()>
        );
        unset!(outbox(&self, _: &str) -> StoreResult<Option<OutboxRecord>>);
        unset!(list_outbox(&self, _: Option<&str>, _: &str) -> StoreResult<Vec<OutboxRecord>>);
        unset!(
            claim_outbox(
                &self,
                _: &str,
                _: &str,
                _: &[u8],
                _: i64,
                _: OutboxState,
            ) -> StoreResult<bool>
        );
        unset!(
            finish_outbox(
                &self,
                _: &str,
                _: OutboxState,
                _: OutboxState,
                _: Option<&str>,
                _: Option<&str>,
            ) -> StoreResult<()>
        );
        unset!(begin_calendar(&self, _: &CalendarChange) -> StoreResult<i64>);
        unset!(finish_calendar(&self, _: &CalendarChange) -> StoreResult<()>);
        unset!(confirm_matter_step(&self, _: &CalendarChange) -> StoreResult<()>);
        unset!(get_setting(&self, _: &str) -> StoreResult<Option<String>>);
        unset!(put_setting(&self, _: &str, _: &str) -> StoreResult<()>);
        unset!(verdict(&self, _: &MailKey) -> StoreResult<Option<Verdict>>);
        unset!(put_verdict(&self, _: &Verdict) -> StoreResult<()>);
        unset!(unjudgeable(&self) -> StoreResult<Vec<Verdict>>);
        unset!(begin_move(&self, _: MoveIntent<'_>, _: Option<i64>) -> StoreResult<i64>);
        unset!(finish_move(&self, _: i64, _: MoveState) -> StoreResult<()>);
        unset!(record_rejected(&self, _: MoveIntent<'_>) -> StoreResult<i64>);
        unset!(open_intents(&self) -> StoreResult<Vec<MoveRecord>>);
        unset!(get_move(&self, _: i64) -> StoreResult<Option<MoveRecord>>);
        unset!(last_move(&self, _: &MailKey) -> StoreResult<Option<MoveRecord>>);
        unset!(recent_moves(&self, _: usize) -> StoreResult<Vec<MoveRecord>>);
        unset!(set_hands_off(&self, _: &MailKey, _: i64) -> StoreResult<()>);
        unset!(is_hands_off(&self, _: &MailKey) -> StoreResult<bool>);
        unset!(recent_corrections(&self, _: usize) -> StoreResult<Vec<Correction>>);
        unset!(mem_lock(&self) -> StoreResult<Box<dyn Send>>);
        unset!(lock(&self) -> StoreResult<Box<dyn Send>>);
    }
    let fallback = Fallback(&store);
    assert_eq!(fallback.matter_calendars().unwrap(), scope);
    for todo_uid in ["step-1", "step-2", "matter-2", "matter-3", "nobody"] {
        assert_eq!(
            bound(&fallback, todo_uid),
            bound(&store, todo_uid),
            "{todo_uid}"
        );
    }
    assert_eq!(
        fallback
            .matter_for_mail(&MailKey("mail-matter-2@example.test".into()))
            .unwrap()
            .as_deref(),
        Some("matter-2")
    );
    assert_eq!(
        fallback
            .matter_for_mail(&MailKey("unlinked@example.test".into()))
            .unwrap(),
        None
    );
    let mut found_by_default = fallback.matters_with_keys(&wanted()).unwrap();
    found_by_default.sort_by_key(|(uid, _)| uid.clone());
    assert_eq!(found_by_default, found);
    assert!(fallback.has_verified_todo_create(&uid()).unwrap());
    assert!(!fallback.has_verified_todo_create(&[]).unwrap());
    assert!(!fallback
        .has_verified_todo_create(&["stagecoach-mail-event-1".to_owned()])
        .unwrap());

    // Once undone, the create verifies nothing.
    let mut undo = receipt("delete", &parent);
    undo.proposed = None;
    undo.before = Some(CalendarSnapshot {
        event: parent,
        source: "BEGIN:VCALENDAR".into(),
    });
    undo.reverses = Some(create.id);
    undo.id = store.begin_calendar(&undo).unwrap();
    undo.mutation = Some(CalendarMutation::Applied {
        object_id: "object.ics".into(),
        event: None,
    });
    store.finish_calendar(&undo).unwrap();
    assert!(!store.has_verified_todo_create(&uid()).unwrap());
    assert!(!fallback.has_verified_todo_create(&uid()).unwrap());
}

#[test]
#[ignore = "manual targeted-lookup micro-benchmark"]
fn targeted_lookups_benchmark() {
    use stagecoach_types::calendar::*;
    use stagecoach_types::matter::*;
    use std::collections::BTreeSet;
    use std::time::Instant;
    let source = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//stagecoach//EN\r\nBEGIN:VTODO\r\nUID:x\r\nSUMMARY:Pay the invoice before the deadline\r\nDUE;VALUE=DATE:20300101\r\nDESCRIPTION:Owner step\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    let item = |uid: &str, revision: &str| Event {
        id: format!("{uid}.ics"),
        uid: uid.into(),
        recurrence_id: None,
        recurring: false,
        component: Component::Todo,
        timezone: Some("UTC".into()),
        organizer: None,
        sequence: 0,
        status: None,
        transparency: None,
        calendar: "Tasks".into(),
        title: "Pay the invoice before the deadline".into(),
        start: None,
        end: None,
        due: Some(EventTime::Date("2030-01-01".into())),
        completed: None,
        priority: None,
        location: None,
        description: Some("Owner step".into()),
        attendees: vec![],
        recurrence: None,
        revision: Some(revision.into()),
        source: None,
        busy: false,
    };
    let receipt = |operation: &str, before: Option<Event>, after: Event| CalendarChange {
        matter_edit: true,
        matter_origin: Some(MatterOrigin {
            mail: MailKey(format!("mail-{}", after.uid)),
            keys: vec![MatterKey {
                kind: KeyKind::Mid,
                value: format!("mid-{}", after.uid),
            }],
        }),
        transfer_matter: None,
        restore_origin: None,
        at: None,
        set_id: None,
        id: 0,
        calendar: "Tasks".into(),
        operation: operation.into(),
        before: before.map(|event| CalendarSnapshot {
            event,
            source: source.into(),
        }),
        proposed: Some(CalendarSnapshot {
            event: after.clone(),
            source: source.into(),
        }),
        mutation: None,
        undo: None,
        reverses: None,
        undone_by: None,
        rejected: false,
    };
    let store = SqliteStore::in_memory().unwrap();
    let count = 500;
    let mut records = Vec::with_capacity(count);
    for i in 0..count {
        let uid = format!("stagecoach-matter-{i:04}@example.test");
        let mut create = receipt("create", None, item(&uid, "\"r1\""));
        create.id = store.begin_calendar(&create).unwrap();
        create.mutation = Some(CalendarMutation::Applied {
            object_id: format!("{uid}.ics"),
            event: Some(item(&uid, "\"r1\"")),
        });
        store.finish_calendar(&create).unwrap();
        for revision in ["\"r2\"", "\"r3\""] {
            let previous = item(
                &uid,
                if revision == "\"r2\"" {
                    "\"r1\""
                } else {
                    "\"r2\""
                },
            );
            let mut update = receipt("update", Some(previous), item(&uid, revision));
            update.id = store.begin_calendar(&update).unwrap();
            update.mutation = Some(CalendarMutation::Applied {
                object_id: format!("{uid}.ics"),
                event: Some(item(&uid, revision)),
            });
            store.finish_calendar(&update).unwrap();
        }
        let mut record = Record {
            matter: Matter {
                uid: uid.clone(),
                title: "Pay the invoice before the deadline".into(),
                kind: MatterKind::UserAction,
                state: State::Open,
                keys: vec![
                    MatterKey {
                        kind: KeyKind::Mid,
                        value: format!("mid-{uid}"),
                    },
                    MatterKey {
                        kind: KeyKind::Order,
                        value: format!("111-222-{:07}", i),
                    },
                ],
                mails: (0..2)
                    .map(|j| LinkedMail {
                        key: MailKey(format!("mail-{i:04}-{j}@example.test")),
                        message_id: Some(format!("mail-{i:04}-{j}@example.test")),
                        ask: Some("Pay".into()),
                        sender_domain: Some("example.test".into()),
                        sent_at: None,
                    })
                    .collect(),
            },
            calendar: "Tasks".into(),
            question: None,
            mem_pointer: None,
            cache: Cache {
                todo: Some(Event {
                    source: Some(source.into()),
                    ..item(&uid, "\"r3\"")
                }),
                mails: vec![],
                outcomes: vec![],
                ..Cache::default()
            },
        };
        // A few bindings recovered by Stagecoach-ID: the to-do uid differs from the matter uid.
        if i % 50 == 0 {
            record.cache.todo = Some(Event {
                source: Some(source.into()),
                ..item(&format!("stagecoach-step-{i:032x}"), "\"r3\"")
            });
        }
        records.push(record);
    }
    store
        .publish_matter_census(&records, &BTreeSet::from(["Tasks".to_owned()]))
        .unwrap();
    assert_eq!(
        store.calendar_changes().unwrap().len(),
        count * 3,
        "three receipts per matter"
    );

    let median = |mut v: Vec<Instant>| {
        v.sort();
        v[v.len() / 2]
    };
    let timed = |samples: usize, f: &mut dyn FnMut()| {
        let starts: Vec<Instant> = (0..samples)
            .map(|_| {
                let start = Instant::now();
                f();
                start
            })
            .collect();
        let mid = median(starts);
        mid.elapsed()
    };
    let uid = &records[7].matter.uid;
    let recovered = records[50].cache.todo.as_ref().unwrap().uid.clone();
    eprintln!(
        "census: matter_census()={:?}",
        timed(7, &mut || {
            assert_eq!(store.matter_census().unwrap().records.len(), count);
        })
    );
    eprintln!(
        "targeted: matters_for_todo(own uid)={:?}, matters_for_todo(recovered uid)={:?}, matter(uid)={:?}",
        timed(11, &mut || {
            assert_eq!(store.matters_for_todo(uid).unwrap().len(), 1)
        }),
        timed(11, &mut || {
            assert_eq!(store.matters_for_todo(&recovered).unwrap().len(), 1)
        }),
        timed(11, &mut || {
            assert!(store.matter(uid).unwrap().is_some())
        })
    );
    eprintln!(
        "mail: matters()+scan={:?}, matter_for_mail={:?}",
        timed(7, &mut || {
            assert!(store.matters().unwrap().iter().any(|r| r
                .matter
                .mails
                .iter()
                .any(|m| m.key.0 == "mail-0007-1@example.test")))
        }),
        timed(11, &mut || {
            assert_eq!(
                store
                    .matter_for_mail(&MailKey("mail-0007-1@example.test".into()))
                    .unwrap()
                    .as_deref(),
                Some(uid.as_str())
            )
        })
    );
    let keys = [MatterKey {
        kind: KeyKind::Order,
        value: "111-222-0000007".into(),
    }];
    eprintln!(
        "keys: matters()+scan={:?}, matters_with_keys={:?}",
        timed(7, &mut || {
            assert!(store.matters().unwrap().iter().any(|r| r
                .matter
                .keys
                .iter()
                .any(|k| k == &keys[0])))
        }),
        timed(11, &mut || {
            assert_eq!(store.matters_with_keys(&keys).unwrap().len(), 1)
        })
    );
    let mail_key = "0007@example.test";
    let identities = [
        "stagecoach-mail-nobody@example.test".to_owned(),
        "stagecoach-matter-nobody@example.test".to_owned(),
        // The to-do Stagecoach created from that mail: `stagecoach-matter-<mail key>`.
        uid.clone(),
    ];
    assert_eq!(identities[2], format!("stagecoach-matter-{mail_key}"));
    // A mail with three parents names eight identities; the cost must not follow.
    let mut thread = Vec::new();
    for mid in ["a", "b", "c", mail_key] {
        thread.push(format!("stagecoach-mail-{mid}"));
        thread.push(format!("stagecoach-matter-{mid}"));
    }
    eprintln!(
        "verified create ({} receipts): has_verified_todo_create(3 identities)={:?}, (8 identities)={:?}, (none)={:?}",
        count * 3,
        timed(11, &mut || {
            assert!(store.has_verified_todo_create(&identities).unwrap())
        }),
        timed(11, &mut || {
            assert!(store.has_verified_todo_create(&thread).unwrap())
        }),
        timed(11, &mut || {
            assert!(!store.has_verified_todo_create(&thread[..6]).unwrap())
        })
    );
}

#[test]
fn calendar_changes_partial_indexes_used_in_query_plans_and_upgrade_v2() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("calendar-partial-indexes.sqlite");
    let store = SqliteStore::open(&path).unwrap();

    let assert_no_bare_table_scan = |label: &str, plan: &[String]| {
        let joined = plan.join("\n");
        for line in plan {
            let is_bare_scan = line.contains("SCAN calendar_changes")
                && !line.contains("USING INDEX")
                && !line.contains("USING COVERING INDEX");
            assert!(
                !is_bare_scan,
                "unexpected bare full table scan on calendar_changes in {label}:\n{joined}"
            );
        }
    };

    // 1. pending_calendar_changes
    let pending_plan = query_plan(&store, super::PENDING_CALENDAR_CHANGES_SQL, []);
    let pending_text = pending_plan.join("\n");
    assert_no_bare_table_scan("pending_calendar_changes", &pending_plan);
    assert!(
        pending_text.contains("USING INDEX calendar_pending"),
        "expected calendar_pending in plan:\n{pending_text}"
    );
    assert!(
        !pending_text.contains("USE TEMP B-TREE"),
        "unexpected temp B-tree sort in pending_calendar_changes:\n{pending_text}"
    );

    // 2. latest_calendar_create
    let create_plan = query_plan(
        &store,
        super::LATEST_CALENDAR_CREATE_SQL,
        rusqlite::params!["cal-events", "uid-1"],
    );
    let create_text = create_plan.join("\n");
    assert_no_bare_table_scan("latest_calendar_create", &create_plan);
    assert!(
        create_text.contains("USING INDEX calendar_create_uid"),
        "expected calendar_create_uid in plan:\n{create_text}"
    );
    assert!(
        !create_text.contains("USE TEMP B-TREE"),
        "unexpected temp B-tree sort in latest_calendar_create:\n{create_text}"
    );

    // 3. transfer_calendar_changes
    let transfer_plan = query_plan(&store, super::TRANSFER_CALENDAR_CHANGES_SQL, []);
    let transfer_text = transfer_plan.join("\n");
    assert_no_bare_table_scan("transfer_calendar_changes", &transfer_plan);
    assert!(
        transfer_text.contains("USING INDEX calendar_transfer"),
        "expected calendar_transfer in plan:\n{transfer_text}"
    );
    assert!(
        !transfer_text.contains("USE TEMP B-TREE"),
        "unexpected temp B-tree sort in transfer_calendar_changes:\n{transfer_text}"
    );

    // 4. applied_todo_updates
    let applied_sql = super::applied_todo_updates_sql(2, 2);
    let applied_plan = query_plan(
        &store,
        &applied_sql,
        rusqlite::params!["todo-1", "todo-2", "rev-1", "rev-2"],
    );
    let applied_text = applied_plan.join("\n");
    assert_no_bare_table_scan("applied_todo_updates", &applied_plan);
    assert!(
        applied_text.contains("USING INDEX calendar_applied_todo_update"),
        "expected calendar_applied_todo_update in plan:\n{applied_text}"
    );

    // 5a. matter_history_calendar_changes (empty revisions)
    let history_empty_plan = query_plan(&store, super::MATTER_HISTORY_EMPTY_SQL, []);
    let history_empty_text = history_empty_plan.join("\n");
    assert_no_bare_table_scan(
        "matter_history_calendar_changes(empty)",
        &history_empty_plan,
    );
    for idx in [
        "calendar_pending",
        "calendar_transfer",
        "calendar_todo_create",
        "INTEGER PRIMARY KEY",
    ] {
        assert!(
            history_empty_text.contains(idx),
            "expected {idx} in matter_history_empty plan:\n{history_empty_text}"
        );
    }

    // 5b. matter_history_calendar_changes (with revisions)
    let history_revs_sql = super::matter_history_with_revisions_sql(2, 2);
    let history_revs_plan = query_plan(
        &store,
        &history_revs_sql,
        rusqlite::params!["todo-1", "todo-2", "rev-1", "rev-2"],
    );
    let history_revs_text = history_revs_plan.join("\n");
    assert_no_bare_table_scan("matter_history_calendar_changes(revs)", &history_revs_plan);
    for idx in [
        "calendar_pending",
        "calendar_transfer",
        "calendar_todo_create",
        "calendar_applied_todo_update",
        "INTEGER PRIMARY KEY",
    ] {
        assert!(
            history_revs_text.contains(idx),
            "expected {idx} in matter_history_revs plan:\n{history_revs_text}"
        );
    }

    // 6. reverses check in begin_calendar
    let reverses_plan = query_plan(
        &store,
        super::CALENDAR_REVERSES_EXISTS_SQL,
        rusqlite::params![42_i64],
    );
    let reverses_text = reverses_plan.join("\n");
    assert_no_bare_table_scan("begin_calendar reverses check", &reverses_plan);
    assert!(
        reverses_text.contains("calendar_reverses"),
        "expected calendar_reverses in plan:\n{reverses_text}"
    );

    // Existing v2 database lacking the new partial indexes:
    // open_read_only must succeed without writing DDL, and open() must add all 6 indexes
    // while keeping user_version == 2.
    let new_indexes = [
        "calendar_pending",
        "calendar_create_uid",
        "calendar_transfer",
        "calendar_todo_create",
        "calendar_applied_todo_update",
        "calendar_reverses",
    ];
    {
        let db = store.db().unwrap();
        for idx in new_indexes {
            db.execute(&format!("DROP INDEX {idx}"), []).unwrap();
        }
    }
    drop(store);

    let has_index = |s: &SqliteStore, name: &str| -> bool {
        s.db()
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
                [name],
                |r| r.get(0),
            )
            .unwrap()
    };

    let ro = SqliteStore::open_read_only(&path).unwrap();
    for idx in new_indexes {
        assert!(
            !has_index(&ro, idx),
            "open_read_only must not create index {idx}"
        );
    }
    assert!(ro.pending_calendar_changes().unwrap().is_empty());
    assert!(ro
        .latest_calendar_create("cal-events", "uid-1")
        .unwrap()
        .is_none());
    assert!(ro.transfer_calendar_changes().unwrap().is_empty());
    assert!(ro.matter_history_calendar_changes(&[]).unwrap().is_empty());
    drop(ro);

    let rw = SqliteStore::open(&path).unwrap();
    for idx in new_indexes {
        assert!(
            has_index(&rw, idx),
            "open() must create index {idx} on existing v2 database"
        );
    }
    let version: i64 = rw
        .db()
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 2);
}

#[test]
fn indexed_calendar_queries_match_unindexed_and_full_scan_on_seeded_history() {
    use stagecoach_types::calendar::*;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seeded-equivalence.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let make_event = |uid: &str, id: &str, cal: &str, rev: &str, comp: Component| Event {
        id: id.into(),
        uid: uid.into(),
        recurrence_id: None,
        recurring: false,
        component: comp,
        timezone: Some("UTC".into()),
        organizer: None,
        sequence: 0,
        status: None,
        transparency: None,
        calendar: cal.into(),
        title: format!("Item {uid}"),
        start: (comp == Component::Event)
            .then(|| EventTime::DateTime("2026-11-15T01:00:00Z".into())),
        end: (comp == Component::Event).then(|| EventTime::DateTime("2026-11-15T02:00:00Z".into())),
        due: None,
        completed: None,
        priority: None,
        location: None,
        description: Some("seeded".into()),
        attendees: vec![],
        recurrence: None,
        revision: Some(rev.into()),
        source: None,
        busy: comp == Component::Event,
    };

    let mut active_revisions = Vec::new();
    {
        let mut db = store.db().unwrap();
        let tx = super::write_transaction(&mut db).unwrap();
        let mut stmt = tx
            .prepare(
                "INSERT INTO calendar_changes(id, body, finished, reverses, set_id, at, seq)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .unwrap();
        let mut next_id = 1_i64;
        let mut insert = |change: &CalendarChange, finished: i64| {
            stmt.execute(rusqlite::params![
                change.id,
                super::encode(change).unwrap(),
                finished,
                if change.rejected {
                    None
                } else {
                    change.reverses
                },
                change.set_id,
                change.at.unwrap_or(1_000),
                change.id
            ])
            .unwrap();
        };

        // 220 applied VEVENT creates (including duplicate UID across revisions + a rejected create)
        for i in 0..220_i64 {
            let uid = if i == 219 {
                "hist-ev-10".to_string()
            } else {
                format!("hist-ev-{i}")
            };
            let ev = make_event(
                &uid,
                &format!("obj-{i}"),
                "cal-events",
                &format!("r-{i}"),
                Component::Event,
            );
            let change = CalendarChange {
                matter_edit: false,
                matter_origin: None,
                transfer_matter: None,
                restore_origin: None,
                at: Some(1_000 + i),
                set_id: Some(format!("s-{}", i / 10)),
                id: next_id,
                calendar: "cal-events".into(),
                operation: "create".into(),
                before: None,
                proposed: Some(CalendarSnapshot {
                    event: ev.clone(),
                    source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
                }),
                mutation: Some(CalendarMutation::Applied {
                    object_id: format!("obj-{i}"),
                    event: Some(ev),
                }),
                undo: None,
                reverses: None,
                undone_by: None,
                rejected: i == 218,
            };
            insert(&change, 1);
            next_id += 1;
        }

        // Unfinished, unconfirmed, queued, and rejected-pending rows
        for (finished, mutation, rejected) in [
            (0_i64, None, false),
            (
                1,
                Some(CalendarMutation::Unconfirmed {
                    object_id: Some("unconf-obj".into()),
                }),
                false,
            ),
            (
                1,
                Some(CalendarMutation::Queued {
                    object_id: "queued-obj".into(),
                }),
                false,
            ),
            (1, None, true),
        ] {
            let ev = make_event(
                &format!("pend-{next_id}"),
                &format!("pobj-{next_id}"),
                "cal-events",
                "pr-1",
                Component::Event,
            );
            let change = CalendarChange {
                matter_edit: false,
                matter_origin: None,
                transfer_matter: None,
                restore_origin: None,
                at: Some(2_000 + next_id),
                set_id: Some("pending-set".into()),
                id: next_id,
                calendar: "cal-events".into(),
                operation: "create".into(),
                before: None,
                proposed: Some(CalendarSnapshot {
                    event: ev,
                    source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
                }),
                mutation,
                undo: None,
                reverses: None,
                undone_by: None,
                rejected,
            };
            insert(&change, finished);
            next_id += 1;
        }

        // Transfer + todo creates + todo updates (including undone, rejected, and >200 chunk overflow)
        for m in 0..210_i64 {
            let uid = format!("todo-{m}");
            let obj_id = format!("t-obj-{m}");
            let rev1 = format!("tr1-{m}");
            let rev2 = format!("tr2-{m}");
            let todo_v1 = make_event(&uid, &obj_id, "cal-todo", &rev1, Component::Todo);
            let todo_v2 = make_event(&uid, &obj_id, "cal-todo", &rev2, Component::Todo);

            let create = CalendarChange {
                matter_edit: true,
                matter_origin: None,
                transfer_matter: (m == 0 || m == 5).then(|| format!("xfer-{m}")),
                restore_origin: None,
                at: Some(3_000 + m),
                set_id: Some(format!("mset-{m}")),
                id: next_id,
                calendar: "cal-todo".into(),
                operation: "create".into(),
                before: None,
                proposed: Some(CalendarSnapshot {
                    event: todo_v1.clone(),
                    source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
                }),
                mutation: Some(CalendarMutation::Applied {
                    object_id: obj_id.clone(),
                    event: Some(todo_v1.clone()),
                }),
                undo: None,
                reverses: None,
                undone_by: None,
                rejected: m == 5, // rejected transfer must be excluded
            };
            insert(&create, 1);
            next_id += 1;

            let update = CalendarChange {
                matter_edit: true,
                matter_origin: None,
                transfer_matter: None,
                restore_origin: None,
                at: Some(4_000 + m),
                set_id: Some(format!("mset-{m}")),
                id: next_id,
                calendar: "cal-todo".into(),
                operation: "update".into(),
                before: Some(CalendarSnapshot {
                    event: todo_v1,
                    source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
                }),
                proposed: Some(CalendarSnapshot {
                    event: todo_v2.clone(),
                    source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
                }),
                mutation: Some(CalendarMutation::Applied {
                    object_id: obj_id.clone(),
                    event: Some(todo_v2),
                }),
                undo: None,
                reverses: None,
                undone_by: (m == 3).then_some(999_999),
                rejected: m == 4,
            };
            insert(&update, 1);
            next_id += 1;

            active_revisions.push(TodoRevision {
                uid,
                calendar: "cal-todo".into(),
                id: obj_id,
                revision: rev2,
            });
        }
        drop(stmt);
        tx.execute("UPDATE change_seq SET next = ?1 WHERE slot = 0", [next_id])
            .unwrap();
        tx.commit().unwrap();
    }

    let all = store.calendar_changes().unwrap();
    let json_val = |v: &Vec<CalendarChange>| serde_json::to_value(v).unwrap();

    let indexed_pending = store.pending_calendar_changes().unwrap();
    let expected_pending: Vec<CalendarChange> = all
        .iter()
        .filter(|c| !c.rejected && !matches!(c.mutation, Some(CalendarMutation::Applied { .. })))
        .cloned()
        .collect();
    assert_eq!(json_val(&indexed_pending), json_val(&expected_pending));

    let indexed_create_hit = store
        .latest_calendar_create("cal-events", "hist-ev-10")
        .unwrap();
    let expected_create_hit = all
        .iter()
        .rev()
        .find(|c| {
            !c.rejected
                && c.operation == "create"
                && c.calendar == "cal-events"
                && c.proposed
                    .as_ref()
                    .is_some_and(|p| p.event.uid == "hist-ev-10")
        })
        .cloned();
    assert_eq!(
        serde_json::to_value(&indexed_create_hit).unwrap(),
        serde_json::to_value(&expected_create_hit).unwrap()
    );
    assert!(store
        .latest_calendar_create("cal-events", "hist-ev-218")
        .unwrap()
        .is_none());

    let indexed_transfers = store.transfer_calendar_changes().unwrap();
    let expected_transfers: Vec<CalendarChange> = all
        .iter()
        .filter(|c| !c.rejected && c.transfer_matter.is_some())
        .cloned()
        .collect();
    assert_eq!(json_val(&indexed_transfers), json_val(&expected_transfers));

    let filter_history = |revs: &[TodoRevision]| -> Vec<CalendarChange> {
        let wanted: std::collections::HashSet<&TodoRevision> = revs.iter().collect();
        all.iter()
            .filter(|c| {
                if c.rejected {
                    return false;
                }
                let is_pending = !matches!(c.mutation, Some(CalendarMutation::Applied { .. }));
                let is_transfer = c.transfer_matter.is_some();
                let is_todo_create = c.operation == "create"
                    && c.proposed
                        .as_ref()
                        .is_some_and(|p| p.event.component == Component::Todo);
                let is_matching_update = c.undone_by.is_none()
                    && c.operation == "update"
                    && matches!(
                        &c.mutation,
                        Some(CalendarMutation::Applied {
                            event: Some(after),
                            ..
                        }) if after.component == Component::Todo
                            && after.revision.as_ref().is_some_and(|rev| {
                                wanted.contains(&TodoRevision {
                                    uid: after.uid.clone(),
                                    calendar: after.calendar.clone(),
                                    id: after.id.clone(),
                                    revision: rev.clone(),
                                })
                            })
                    );
                is_pending || is_transfer || is_todo_create || is_matching_update
            })
            .cloned()
            .collect()
    };

    let indexed_history_empty = store.matter_history_calendar_changes(&[]).unwrap();
    assert_eq!(
        json_val(&indexed_history_empty),
        json_val(&filter_history(&[]))
    );
    let indexed_history_small = store
        .matter_history_calendar_changes(&active_revisions[..15])
        .unwrap();
    assert_eq!(
        json_val(&indexed_history_small),
        json_val(&filter_history(&active_revisions[..15]))
    );
    let indexed_history_large = store
        .matter_history_calendar_changes(&active_revisions)
        .unwrap();
    assert_eq!(
        json_val(&indexed_history_large),
        json_val(&filter_history(&active_revisions))
    );

    // Drop the partial indexes and verify read-only open returns identical results without them.
    {
        let db = store.db().unwrap();
        for idx in [
            "calendar_pending",
            "calendar_create_uid",
            "calendar_transfer",
            "calendar_todo_create",
            "calendar_applied_todo_update",
            "calendar_reverses",
        ] {
            db.execute(&format!("DROP INDEX {idx}"), []).unwrap();
        }
    }
    drop(store);

    let ro = SqliteStore::open_read_only(&path).unwrap();
    assert_eq!(
        json_val(&ro.pending_calendar_changes().unwrap()),
        json_val(&indexed_pending)
    );
    assert_eq!(
        serde_json::to_value(
            ro.latest_calendar_create("cal-events", "hist-ev-10")
                .unwrap()
        )
        .unwrap(),
        serde_json::to_value(&indexed_create_hit).unwrap()
    );
    assert_eq!(
        json_val(&ro.transfer_calendar_changes().unwrap()),
        json_val(&indexed_transfers)
    );
    assert_eq!(
        json_val(&ro.matter_history_calendar_changes(&[]).unwrap()),
        json_val(&indexed_history_empty)
    );
    assert_eq!(
        json_val(
            &ro.matter_history_calendar_changes(&active_revisions)
                .unwrap()
        ),
        json_val(&indexed_history_large)
    );
}

#[test]
#[ignore = "manual calendar_changes scaling micro-benchmark"]
fn benchmark_calendar_changes_scaling_2k_10k_50k() {
    use stagecoach_types::calendar::*;
    use std::time::Instant;

    let median_us = |iters: usize, f: &mut dyn FnMut()| -> u128 {
        let mut samples = Vec::with_capacity(iters);
        for _ in 0..iters {
            let t = Instant::now();
            f();
            samples.push(t.elapsed().as_micros());
        }
        samples.sort_unstable();
        samples[samples.len() / 2]
    };

    let pad = "X".repeat(512);
    let make_event = |uid: &str, id: &str, cal: &str, rev: &str, comp: Component| Event {
        id: id.into(),
        uid: uid.into(),
        recurrence_id: None,
        recurring: false,
        component: comp,
        timezone: Some("UTC".into()),
        organizer: None,
        sequence: 0,
        status: None,
        transparency: None,
        calendar: cal.into(),
        title: format!("Item {uid}"),
        start: (comp == Component::Event)
            .then(|| EventTime::DateTime("2026-11-15T01:00:00Z".into())),
        end: (comp == Component::Event).then(|| EventTime::DateTime("2026-11-15T02:00:00Z".into())),
        due: None,
        completed: None,
        priority: None,
        location: None,
        description: Some(pad.clone()),
        attendees: vec![],
        recurrence: None,
        revision: Some(rev.into()),
        source: None,
        busy: comp == Component::Event,
    };

    for total_rows in [2_000_i64, 10_000, 50_000] {
        let store = SqliteStore::in_memory().unwrap();
        let active_revisions: Vec<TodoRevision>;
        {
            let mut db = store.db().unwrap();
            let tx = super::write_transaction(&mut db).unwrap();
            let mut stmt = tx
                .prepare(
                    "INSERT INTO calendar_changes(id, body, finished, reverses, set_id, at, seq)
                     VALUES(?1, ?2, ?3, NULL, ?4, ?5, ?6)",
                )
                .unwrap();
            let mut seq = 1_i64;
            let hist_count = total_rows - 42;
            for i in 0..hist_count {
                let uid = format!("hist-event-{i}");
                let ev = make_event(
                    &uid,
                    &format!("obj-{i}"),
                    "cal-events",
                    &format!("r-{i}"),
                    Component::Event,
                );
                let change = CalendarChange {
                    matter_edit: false,
                    matter_origin: None,
                    transfer_matter: None,
                    restore_origin: None,
                    at: Some(1_000 + i),
                    set_id: Some(format!("hist-set-{}", i / 5)),
                    id: i + 1,
                    calendar: "cal-events".into(),
                    operation: "create".into(),
                    before: None,
                    proposed: Some(CalendarSnapshot {
                        event: ev.clone(),
                        source: format!(
                            "BEGIN:VCALENDAR\r\nDESCRIPTION:{pad}\r\nEND:VCALENDAR\r\n"
                        ),
                    }),
                    mutation: Some(CalendarMutation::Applied {
                        object_id: format!("obj-{i}"),
                        event: Some(ev),
                    }),
                    undo: None,
                    reverses: None,
                    undone_by: None,
                    rejected: false,
                };
                stmt.execute(rusqlite::params![
                    change.id,
                    super::encode(&change).unwrap(),
                    1_i64,
                    change.set_id,
                    1_000 + i,
                    seq
                ])
                .unwrap();
                seq += 1;
            }
            let mut next_id = hist_count + 1;
            let mut revs = Vec::new();
            for m in 0..20_i64 {
                let uid = format!("stagecoach-matter-{m}");
                let obj_id = format!("todo-obj-{m}");
                let rev1 = format!("todo-r1-{m}");
                let rev2 = format!("todo-r2-{m}");
                let todo_v1 = make_event(&uid, &obj_id, "cal-todo", &rev1, Component::Todo);
                let todo_v2 = make_event(&uid, &obj_id, "cal-todo", &rev2, Component::Todo);
                let create = CalendarChange {
                    matter_edit: true,
                    matter_origin: None,
                    transfer_matter: (m == 0).then(|| "transfer-uid-0".into()),
                    restore_origin: None,
                    at: Some(100_000 + m),
                    set_id: Some(format!("matter-set-{m}")),
                    id: next_id,
                    calendar: "cal-todo".into(),
                    operation: "create".into(),
                    before: None,
                    proposed: Some(CalendarSnapshot {
                        event: todo_v1.clone(),
                        source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
                    }),
                    mutation: Some(CalendarMutation::Applied {
                        object_id: obj_id.clone(),
                        event: Some(todo_v1.clone()),
                    }),
                    undo: None,
                    reverses: None,
                    undone_by: None,
                    rejected: false,
                };
                stmt.execute(rusqlite::params![
                    create.id,
                    super::encode(&create).unwrap(),
                    1_i64,
                    create.set_id,
                    100_000 + m,
                    seq
                ])
                .unwrap();
                next_id += 1;
                seq += 1;

                let update = CalendarChange {
                    matter_edit: true,
                    matter_origin: None,
                    transfer_matter: None,
                    restore_origin: None,
                    at: Some(200_000 + m),
                    set_id: Some(format!("matter-set-{m}")),
                    id: next_id,
                    calendar: "cal-todo".into(),
                    operation: "update".into(),
                    before: Some(CalendarSnapshot {
                        event: todo_v1,
                        source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
                    }),
                    proposed: Some(CalendarSnapshot {
                        event: todo_v2.clone(),
                        source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
                    }),
                    mutation: Some(CalendarMutation::Applied {
                        object_id: obj_id.clone(),
                        event: Some(todo_v2),
                    }),
                    undo: None,
                    reverses: None,
                    undone_by: None,
                    rejected: false,
                };
                stmt.execute(rusqlite::params![
                    update.id,
                    super::encode(&update).unwrap(),
                    1_i64,
                    update.set_id,
                    200_000 + m,
                    seq
                ])
                .unwrap();
                revs.push(TodoRevision {
                    uid,
                    calendar: "cal-todo".into(),
                    id: obj_id,
                    revision: rev2,
                });
                next_id += 1;
                seq += 1;
            }
            // Add 2 pending rows
            for p in 0..2_i64 {
                let uid = format!("pending-event-{p}");
                let ev = make_event(
                    &uid,
                    &format!("p-obj-{p}"),
                    "cal-events",
                    &format!("pr-{p}"),
                    Component::Event,
                );
                let change = CalendarChange {
                    matter_edit: false,
                    matter_origin: None,
                    transfer_matter: None,
                    restore_origin: None,
                    at: Some(300_000 + p),
                    set_id: Some("pending-set".into()),
                    id: next_id,
                    calendar: "cal-events".into(),
                    operation: "create".into(),
                    before: None,
                    proposed: Some(CalendarSnapshot {
                        event: ev,
                        source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
                    }),
                    mutation: None,
                    undo: None,
                    reverses: None,
                    undone_by: None,
                    rejected: false,
                };
                stmt.execute(rusqlite::params![
                    change.id,
                    super::encode(&change).unwrap(),
                    0_i64,
                    change.set_id,
                    300_000 + p,
                    seq
                ])
                .unwrap();
                next_id += 1;
                seq += 1;
            }
            drop(stmt);
            tx.execute("UPDATE change_seq SET next = ?1 WHERE slot = 0", [seq])
                .unwrap();
            tx.commit().unwrap();
            active_revisions = revs;
        }

        let target_uid = format!("hist-event-{}", total_rows - 43);
        let iters = 7;
        let pending_us = median_us(iters, &mut || {
            assert_eq!(store.pending_calendar_changes().unwrap().len(), 2);
        });
        let create_hit_us = median_us(iters, &mut || {
            assert!(store
                .latest_calendar_create("cal-events", &target_uid)
                .unwrap()
                .is_some());
        });
        let create_miss_us = median_us(iters, &mut || {
            assert!(store
                .latest_calendar_create("cal-events", "hist-event-missing")
                .unwrap()
                .is_none());
        });
        let transfer_us = median_us(iters, &mut || {
            assert_eq!(store.transfer_calendar_changes().unwrap().len(), 1);
        });
        let applied_us = median_us(iters, &mut || {
            assert_eq!(
                store.applied_todo_updates(&active_revisions).unwrap().len(),
                20
            );
        });
        let history_empty_us = median_us(iters, &mut || {
            assert_eq!(
                store.matter_history_calendar_changes(&[]).unwrap().len(),
                22
            );
        });
        let history_revs_us = median_us(iters, &mut || {
            assert_eq!(
                store
                    .matter_history_calendar_changes(&active_revisions)
                    .unwrap()
                    .len(),
                42
            );
        });
        eprintln!(
            "scaling ({total_rows} rows, median us): \
             pending={pending_us}us, create_hit={create_hit_us}us, create_miss={create_miss_us}us, \
             transfer={transfer_us}us, applied_todo_updates={applied_us}us, \
             matter_history_empty={history_empty_us}us, matter_history_revs={history_revs_us}us"
        );
    }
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

fn judged_verdict(key: &str) -> Verdict {
    Verdict {
        score: None,
        key: MailKey(key.into()),
        body: VerdictBody::Judged {
            kind: Kind::Reference,
            folder: Some("Work".into()),
            content_class: "general".into(),
            suggest_delete: false,
            next_step: "".into(),
            deadline: None,
            events: vec![],
            attachment_unread: false,
        },
        model: "model".into(),
        policy: "policy".into(),
        at: 123,
    }
}

#[test]
fn batch_move_methods_rollback_atomically_and_commit_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("batch_moves.db");
    let store = SqliteStore::open(&path).unwrap();

    // Seed verdicts for cli/mcp move_verdicts verification.
    let keys: Vec<MailKey> = (0..5)
        .map(|i| MailKey(format!("k{i}@example.test")))
        .collect();
    for k in &keys {
        store.put_verdict(&judged_verdict(&k.0)).unwrap();
    }

    // 1. begin_moves hitting a closed set mid-batch rolls back atomically.
    store.close_set("closed-set", "owner", 100).unwrap();
    let seq_before: i64 = store
        .db()
        .unwrap()
        .query_row("SELECT next FROM change_seq WHERE slot=0", [], |r| r.get(0))
        .unwrap();
    let bad_intents = vec![
        (
            MoveIntent {
                key: &keys[0],
                from: "INBOX",
                to: "Archive",
                via: "cli",
                at: 101,
                set_id: Some("open-set"),
                label: None,
            },
            None,
        ),
        (
            MoveIntent {
                key: &keys[1],
                from: "INBOX",
                to: "Archive",
                via: "mcp",
                at: 101,
                set_id: Some("closed-set"),
                label: None,
            },
            None,
        ),
    ];
    let err = store.begin_moves(&bad_intents).unwrap_err();
    assert!(err.to_string().contains("closed for undo"));
    assert!(store.open_intents().unwrap().is_empty());
    let seq_after: i64 = store
        .db()
        .unwrap()
        .query_row("SELECT next FROM change_seq WHERE slot=0", [], |r| r.get(0))
        .unwrap();
    assert_eq!(seq_after, seq_before);
    let mv_count: i64 = store
        .db()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM move_verdicts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mv_count, 0);

    // 2. record_rejected_batch hitting a closed set mid-batch rolls back atomically.
    let bad_rejected = vec![
        MoveIntent {
            key: &keys[0],
            from: "INBOX",
            to: "Archive",
            via: "sync",
            at: 102,
            set_id: Some("open-set"),
            label: None,
        },
        MoveIntent {
            key: &keys[1],
            from: "INBOX",
            to: "Archive",
            via: "sync",
            at: 102,
            set_id: Some("closed-set"),
            label: None,
        },
    ];
    assert!(store.record_rejected_batch(&bad_rejected).is_err());
    assert!(store.recent_moves(10).unwrap().is_empty());

    // 3. Valid begin_moves commits all intents + move_verdicts in 1 WAL commit.
    let before_commits = wal_commit_count(&path);
    let good_intents: Vec<_> = keys
        .iter()
        .enumerate()
        .map(|(i, k)| {
            (
                MoveIntent {
                    key: k,
                    from: "INBOX",
                    to: "Archive",
                    via: if i % 2 == 0 { "cli" } else { "mcp" },
                    at: 103,
                    set_id: Some("open-set"),
                    label: Some("batch"),
                },
                None,
            )
        })
        .collect();
    let ids = store.begin_moves(&good_intents).unwrap();
    assert_eq!(ids.len(), 5);
    assert_eq!(wal_commit_count(&path) - before_commits, 1);
    let mv_count: i64 = store
        .db()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM move_verdicts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mv_count, 5);

    // 4. finish_moves hitting a missing move ID mid-batch rolls back atomically.
    let err = store
        .finish_moves(&[
            (ids[0], MoveState::Executed),
            (ids[1], MoveState::Executed),
            (999_999, MoveState::Executed),
        ])
        .unwrap_err();
    assert!(err.to_string().contains("missing or already finished"));
    assert_eq!(store.open_intents().unwrap().len(), 5);

    // 5. Valid finish_moves commits all 5 in 1 WAL commit.
    let before_commits = wal_commit_count(&path);
    let finishes: Vec<_> = ids.iter().map(|&id| (id, MoveState::Executed)).collect();
    store.finish_moves(&finishes).unwrap();
    assert_eq!(wal_commit_count(&path) - before_commits, 1);
    assert!(store.open_intents().unwrap().is_empty());

    // 6. matter_mail_locations matches matter_mail_location across executed, rejected, missing.
    let rejected_key = MailKey("only-rejected@example.test".into());
    store
        .record_rejected_batch(&[MoveIntent {
            key: &rejected_key,
            from: "INBOX",
            to: "Archive",
            via: "sync",
            at: 104,
            set_id: Some("open-set"),
            label: None,
        }])
        .unwrap();
    let missing_key = MailKey("missing@example.test".into());
    let mut lookup_keys = keys.clone();
    lookup_keys.push(rejected_key.clone());
    lookup_keys.push(missing_key.clone());
    lookup_keys.push(keys[0].clone()); // duplicate key
    let locs = store.matter_mail_locations(&lookup_keys).unwrap();
    assert_eq!(locs.len(), 5);
    for k in &keys {
        assert_eq!(locs.get(k), store.matter_mail_location(k).unwrap().as_ref());
    }
    assert!(!locs.contains_key(&rejected_key));
    assert!(!locs.contains_key(&missing_key));
}

#[test]
fn publish_judgment_wave_commits_once_and_skips_conflicting_items() {
    use crate::{event_reviews, save_event_reviews};
    use stagecoach_types::mail_event::EventReview;
    use stagecoach_types::WaveConflict;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wave.db");
    let store = SqliteStore::open(&path).unwrap();

    let make_msg = |k: &str| Message {
        envelope: Envelope {
            at: Location {
                folder: "INBOX".into(),
                id: k.into(),
            },
            key: MailKey(k.into()),
            from_name: "Alice".into(),
            from_addr: "a@example.test".into(),
            subject: format!("Subject {k}"),
            date: "2026-11-25T10:00:00Z".into(),
            seen: false,
            flagged: false,
            has_attachment: false,
        },
        in_reply_to: vec![],
        references: vec![],
        list_id: None,
        body_text: "body".into(),
        attachments: vec![],
    };
    let make_review = |k: &str, title: &str| EventReview {
        key: MailKey(k.into()),
        event_index: 1,
        title: title.into(),
        reason: "unconfirmed".into(),
        change_kind: EventChangeKind::Create,
        start: "2026-12-01".into(),
        end: None,
        has_attendees: false,
        confirmed: false,
        subject: format!("Subject {k}"),
        sender: "a@example.test".into(),
        folder: "INBOX".into(),
        recorded_at: 100,
    };

    // Conflict on the 2nd item must skip only that item (returning its winner and preserving
    // its existing EVENT_REVIEWS), while committing the 1st item atomically in 1 WAL commit.
    let v0 = judged_verdict("w0@example.test");
    let v1 = judged_verdict("w1@example.test");
    let concurrent = Verdict {
        at: 999,
        ..judged_verdict("w1@example.test")
    };
    store.put_verdict(&concurrent).unwrap();
    let winner_review = make_review("w1@example.test", "Winner review");
    save_event_reviews(&store, std::slice::from_ref(&winner_review)).unwrap();

    let m0 = make_msg("w0@example.test");
    let m1 = make_msg("w1@example.test");
    let r0 = [make_review("w0@example.test", "Review 0")];
    let r1 = [make_review("w1@example.test", "Stale review 1")];
    let before = wal_commit_count(&path);
    let conflicts = store
        .publish_judgment_wave(&[
            JudgmentWaveItem {
                expected_verdict: None,
                verdict: &v0,
                retry: false,
                input: Some(&m0),
                reviews: &r0,
            },
            JudgmentWaveItem {
                expected_verdict: None, // stale: concurrent verdict exists
                verdict: &v1,
                retry: false,
                input: Some(&m1),
                reviews: &r1,
            },
        ])
        .unwrap();
    assert_eq!(wal_commit_count(&path) - before, 1);
    assert_eq!(
        conflicts,
        vec![WaveConflict {
            index: 1,
            winner: Some(concurrent.clone()),
        }]
    );
    assert_eq!(store.verdict(&v0.key).unwrap(), Some(v0.clone()));
    assert_eq!(store.verdict(&v1.key).unwrap(), Some(concurrent.clone()));
    assert_eq!(store.matter_inputs().unwrap().len(), 1);
    assert_eq!(store.matter_inputs().unwrap()[0].1.key, v0.key);
    let reviews = event_reviews(&store).unwrap();
    assert_eq!(reviews.len(), 2);
    assert!(reviews.contains(&winner_review));
    assert!(reviews.contains(&r0[0]));

    // All-conflicting wave performs 0 WAL commits.
    let before = wal_commit_count(&path);
    let all_conflicts = store
        .publish_judgment_wave(&[JudgmentWaveItem {
            expected_verdict: None,
            verdict: &v1,
            retry: false,
            input: Some(&m1),
            reviews: &r1,
        }])
        .unwrap();
    assert_eq!(wal_commit_count(&path) - before, 0);
    assert_eq!(
        all_conflicts,
        vec![WaveConflict {
            index: 0,
            winner: Some(concurrent),
        }]
    );

    // Valid wave with 10 items + deferred inputs + reviews commits in 1 WAL commit.
    let msgs: Vec<_> = (0..10)
        .map(|i| make_msg(&format!("ok{i}@example.test")))
        .collect();
    let verdicts_vec: Vec<_> = (0..10)
        .map(|i| judged_verdict(&format!("ok{i}@example.test")))
        .collect();
    let reviews_vec: Vec<_> = (0..10)
        .map(|i| vec![make_review(&format!("ok{i}@example.test"), "Review")])
        .collect();
    let wave: Vec<_> = (0..10)
        .map(|i| JudgmentWaveItem {
            expected_verdict: None,
            verdict: &verdicts_vec[i],
            retry: false,
            input: Some(&msgs[i]),
            reviews: &reviews_vec[i],
        })
        .collect();
    let before_commits = wal_commit_count(&path);
    assert!(store.publish_judgment_wave(&wave).unwrap().is_empty());
    assert_eq!(wal_commit_count(&path) - before_commits, 1);
    assert_eq!(store.matter_inputs().unwrap().len(), 11);
    assert_eq!(event_reviews(&store).unwrap().len(), 12);
}

#[test]
fn publish_judgment_wave_default_and_sqlite_match_on_duplicate_keys() {
    use crate::event_reviews;
    use stagecoach_types::anyhow_free::Result;
    use stagecoach_types::calendar::CalendarChange;
    use stagecoach_types::mail_event::EventReview;
    use stagecoach_types::{ChangeRecord, OutboxRecord, OutboxState};

    // Wrapper that delegates single-item methods to SqliteStore so it exercises
    // the default `Store::publish_judgment_wave` trait implementation.
    struct DefaultWaveStore<'a>(&'a SqliteStore);
    macro_rules! unset {
        ($($signature:tt)*) => { fn $($signature)* { unimplemented!() } };
    }
    impl Store for DefaultWaveStore<'_> {
        fn verdict(&self, key: &MailKey) -> Result<Option<Verdict>> {
            self.0.verdict(key)
        }
        fn put_verdict(&self, v: &Verdict) -> Result<()> {
            self.0.put_verdict(v)
        }
        fn publish_judgment(&self, verdict: &Verdict, input: Option<&Message>) -> Result<()> {
            self.0.publish_judgment(verdict, input)
        }
        fn get_setting(&self, key: &str) -> Result<Option<String>> {
            self.0.get_setting(key)
        }
        fn put_setting(&self, key: &str, value: &str) -> Result<()> {
            self.0.put_setting(key, value)
        }
        unset!(matters(&self) -> Result<Vec<stagecoach_types::matter::Record>>);
        unset!(matter_census(&self) -> Result<stagecoach_types::matter::MatterCensus>);
        unset!(calendar_changes(&self) -> Result<Vec<CalendarChange>>);
        unset!(calendar_change(&self, _: i64) -> Result<Option<CalendarChange>>);
        unset!(matter_deliveries(&self) -> Result<Vec<stagecoach_types::matter::Delivery>>);
        unset!(claim_matter_delivery(&self, _: &str, _: &str) -> Result<bool>);
        unset!(
            finish_matter_delivery(
                &self,
                _: &stagecoach_types::matter::Delivery,
                _: &str,
                _: &str,
            ) -> Result<()>
        );
        unset!(matter_mail_location(&self, _: &MailKey) -> Result<Option<MoveRecord>>);
        unset!(matter_inputs(&self) -> Result<Vec<stagecoach_types::MatterInput>>);
        unset!(sent_header(&self, _: &MailKey) -> Result<Option<Message>>);
        unset!(cache_sent_header(&self, _: &Message) -> Result<()>);
        unset!(has_sent_receipt(&self, _: &str, _: &MailKey) -> Result<bool>);
        unset!(finish_matter_mail(&self, _: &MailKey) -> Result<()>);
        unset!(
            commit_matter_changes(
                &self,
                _: &str,
                _: Option<&stagecoach_types::matter::Record>,
                _: &CalendarChange,
                _: &[i64],
            ) -> Result<CalendarChange>
        );
        unset!(
            publish_matter_census(
                &self,
                _: &[stagecoach_types::matter::Record],
                _: &std::collections::BTreeSet<String>,
            ) -> Result<()>
        );
        unset!(changes(&self, _: Option<&str>, _: &str) -> Result<Vec<ChangeRecord>>);
        unset!(close_set(&self, _: &str, _: &str, _: i64) -> Result<()>);
        unset!(set_is_closed(&self, _: &str) -> Result<bool>);
        unset!(insert_outbox(&self, _: &OutboxRecord) -> Result<()>);
        unset!(
            replace_pending_mail(&self, _: &str, _: &[u8], _: i64, _: &OutboxRecord) -> Result<()>
        );
        unset!(outbox(&self, _: &str) -> Result<Option<OutboxRecord>>);
        unset!(list_outbox(&self, _: Option<&str>, _: &str) -> Result<Vec<OutboxRecord>>);
        unset!(
            claim_outbox(&self, _: &str, _: &str, _: &[u8], _: i64, _: OutboxState) -> Result<bool>
        );
        unset!(
            finish_outbox(
                &self,
                _: &str,
                _: OutboxState,
                _: OutboxState,
                _: Option<&str>,
                _: Option<&str>,
            ) -> Result<()>
        );
        unset!(begin_calendar(&self, _: &CalendarChange) -> Result<i64>);
        unset!(finish_calendar(&self, _: &CalendarChange) -> Result<()>);
        unset!(confirm_matter_step(&self, _: &CalendarChange) -> Result<()>);
        unset!(unjudgeable(&self) -> Result<Vec<Verdict>>);
        unset!(begin_move(&self, _: MoveIntent<'_>, _: Option<i64>) -> Result<i64>);
        unset!(finish_move(&self, _: i64, _: MoveState) -> Result<()>);
        unset!(record_rejected(&self, _: MoveIntent<'_>) -> Result<i64>);
        unset!(open_intents(&self) -> Result<Vec<MoveRecord>>);
        unset!(get_move(&self, _: i64) -> Result<Option<MoveRecord>>);
        unset!(last_move(&self, _: &MailKey) -> Result<Option<MoveRecord>>);
        unset!(recent_moves(&self, _: usize) -> Result<Vec<MoveRecord>>);
        unset!(set_hands_off(&self, _: &MailKey, _: i64) -> Result<()>);
        unset!(is_hands_off(&self, _: &MailKey) -> Result<bool>);
        unset!(recent_corrections(&self, _: usize) -> Result<Vec<Correction>>);
        unset!(mem_lock(&self) -> Result<Box<dyn Send>>);
        unset!(lock(&self) -> Result<Box<dyn Send>>);
    }

    let make_review = |k: &str, title: &str| EventReview {
        key: MailKey(k.into()),
        event_index: 1,
        title: title.into(),
        reason: "unconfirmed".into(),
        change_kind: EventChangeKind::Create,
        start: "2026-12-01".into(),
        end: None,
        has_attendees: false,
        confirmed: false,
        subject: "Subject".into(),
        sender: "a@example.test".into(),
        folder: "INBOX".into(),
        recorded_at: 100,
    };

    let v_first = Verdict {
        at: 10,
        ..judged_verdict("dup@example.test")
    };
    let v_second = Verdict {
        at: 20,
        ..judged_verdict("dup@example.test")
    };
    let v_stale = Verdict {
        at: 30,
        ..judged_verdict("dup@example.test")
    };
    let r_first = [make_review("dup@example.test", "First")];
    let r_second = [make_review("dup@example.test", "Second")];
    let r_stale = [make_review("dup@example.test", "Stale")];

    let items = [
        // 0: publishes v_first with r_first
        JudgmentWaveItem {
            expected_verdict: None,
            verdict: &v_first,
            retry: false,
            input: None,
            reviews: &r_first,
        },
        // 1: duplicate key expecting v_first -> succeeds and replaces review with r_second
        JudgmentWaveItem {
            expected_verdict: Some(&v_first),
            verdict: &v_second,
            retry: false,
            input: None,
            reviews: &r_second,
        },
        // 2: duplicate key with stale expected_verdict None -> conflicts with winner v_second
        JudgmentWaveItem {
            expected_verdict: None,
            verdict: &v_stale,
            retry: false,
            input: None,
            reviews: &r_stale,
        },
    ];

    let sqlite_store = SqliteStore::in_memory().unwrap();
    let default_backing = SqliteStore::in_memory().unwrap();
    let default_store = DefaultWaveStore(&default_backing);

    let sqlite_conflicts = sqlite_store.publish_judgment_wave(&items).unwrap();
    let default_conflicts = default_store.publish_judgment_wave(&items).unwrap();
    assert_eq!(sqlite_conflicts, default_conflicts);
    assert_eq!(sqlite_conflicts.len(), 1);
    assert_eq!(sqlite_conflicts[0].index, 2);
    assert_eq!(sqlite_conflicts[0].winner.as_ref(), Some(&v_second));

    assert_eq!(
        sqlite_store.verdict(&v_first.key).unwrap(),
        default_backing.verdict(&v_first.key).unwrap()
    );
    assert_eq!(sqlite_store.verdict(&v_first.key).unwrap(), Some(v_second));
    assert_eq!(
        event_reviews(&sqlite_store).unwrap(),
        event_reviews(&default_backing).unwrap()
    );
    assert_eq!(event_reviews(&sqlite_store).unwrap(), r_second);
}

#[test]
#[ignore = "manual disk-backed batch write benchmark"]
fn batch_writes_disk_benchmark() {
    use crate::{event_reviews, save_event_reviews};
    use stagecoach_types::mail_event::EventReview;
    use stagecoach_types::matter::*;
    use std::collections::BTreeSet;
    use std::time::Instant;

    let n = 100usize;
    let dir = tempfile::tempdir().unwrap();

    // 1. Moves: 2N commits vs 2 commits
    let single_moves_path = dir.path().join("moves_single.db");
    let single_moves = SqliteStore::open(&single_moves_path).unwrap();
    let keys: Vec<MailKey> = (0..n)
        .map(|i| MailKey(format!("m{i}@example.test")))
        .collect();
    let c0 = wal_commit_count(&single_moves_path);
    let t0 = Instant::now();
    for k in &keys {
        let id = single_moves
            .begin_move(
                MoveIntent {
                    key: k,
                    from: "INBOX",
                    to: "Archive",
                    via: "sync",
                    at: 100,
                    set_id: Some("set-s"),
                    label: None,
                },
                None,
            )
            .unwrap();
        single_moves.finish_move(id, MoveState::Executed).unwrap();
    }
    let single_moves_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let single_moves_commits = wal_commit_count(&single_moves_path) - c0;

    let batch_moves_path = dir.path().join("moves_batch.db");
    let batch_moves = SqliteStore::open(&batch_moves_path).unwrap();
    let c0 = wal_commit_count(&batch_moves_path);
    let t0 = Instant::now();
    let intents: Vec<_> = keys
        .iter()
        .map(|k| {
            (
                MoveIntent {
                    key: k,
                    from: "INBOX",
                    to: "Archive",
                    via: "sync",
                    at: 100,
                    set_id: Some("set-b"),
                    label: None,
                },
                None,
            )
        })
        .collect();
    let ids = batch_moves.begin_moves(&intents).unwrap();
    let finishes: Vec<_> = ids
        .into_iter()
        .map(|id| (id, MoveState::Executed))
        .collect();
    batch_moves.finish_moves(&finishes).unwrap();
    let batch_moves_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let batch_moves_commits = wal_commit_count(&batch_moves_path) - c0;
    assert_eq!(single_moves_commits, 2 * n);
    assert_eq!(batch_moves_commits, 2);

    // 2. Reconciliation: M commits vs 1 commit
    let calendars: BTreeSet<String> = ["action".into(), "waiting".into()].into_iter().collect();
    let records: Vec<Record> = (0..n)
        .map(|i| Record {
            matter: Matter {
                uid: format!("matter-{i}"),
                title: format!("Matter {i}"),
                kind: MatterKind::UserAction,
                state: State::Open,
                keys: vec![MatterKey {
                    kind: KeyKind::Mid,
                    value: format!("mid-{i}"),
                }],
                mails: vec![LinkedMail {
                    key: MailKey(format!("mm-{i}@example.test")),
                    message_id: Some(format!("<mm-{i}@example.test>")),
                    ask: Some("check".into()),
                    sent_at: None,
                    sender_domain: Some("example.test".into()),
                }],
            },
            calendar: "action".into(),
            question: None,
            mem_pointer: None,
            cache: Cache::default(),
        })
        .collect();

    let single_rec_path = dir.path().join("rec_single.db");
    let single_rec = SqliteStore::open(&single_rec_path).unwrap();
    let c0 = wal_commit_count(&single_rec_path);
    let t0 = Instant::now();
    for r in &records {
        single_rec
            .publish_matter_census(std::slice::from_ref(r), &calendars)
            .unwrap();
    }
    let single_rec_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let single_rec_commits = wal_commit_count(&single_rec_path) - c0;

    let batch_rec_path = dir.path().join("rec_batch.db");
    let batch_rec = SqliteStore::open(&batch_rec_path).unwrap();
    let c0 = wal_commit_count(&batch_rec_path);
    let t0 = Instant::now();
    batch_rec
        .publish_matter_census(&records, &calendars)
        .unwrap();
    let batch_rec_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let batch_rec_commits = wal_commit_count(&batch_rec_path) - c0;
    assert_eq!(single_rec_commits, n);
    assert_eq!(batch_rec_commits, 1);

    // 3. Sync wave: 2K commits vs 1 commit
    let verdicts_vec: Vec<Verdict> = (0..n)
        .map(|i| judged_verdict(&format!("wv-{i}@example.test")))
        .collect();
    let reviews_vec: Vec<Vec<EventReview>> = (0..n)
        .map(|i| {
            vec![EventReview {
                key: MailKey(format!("wv-{i}@example.test")),
                event_index: 1,
                title: "Event".into(),
                reason: "unconfirmed".into(),
                change_kind: EventChangeKind::Create,
                start: "2026-12-01".into(),
                end: None,
                has_attendees: false,
                confirmed: false,
                subject: "Subj".into(),
                sender: "a@example.test".into(),
                folder: "INBOX".into(),
                recorded_at: 100,
            }]
        })
        .collect();

    let single_wave_path = dir.path().join("wave_single.db");
    let single_wave = SqliteStore::open(&single_wave_path).unwrap();
    let c0 = wal_commit_count(&single_wave_path);
    let t0 = Instant::now();
    for i in 0..n {
        single_wave
            .publish_judgment(&verdicts_vec[i], None)
            .unwrap();
        let mut all = event_reviews(&single_wave).unwrap();
        all.extend(reviews_vec[i].iter().cloned());
        save_event_reviews(&single_wave, &all).unwrap();
    }
    let single_wave_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let single_wave_commits = wal_commit_count(&single_wave_path) - c0;

    let batch_wave_path = dir.path().join("wave_batch.db");
    let batch_wave = SqliteStore::open(&batch_wave_path).unwrap();
    let wave_items: Vec<_> = (0..n)
        .map(|i| JudgmentWaveItem {
            expected_verdict: None,
            verdict: &verdicts_vec[i],
            retry: false,
            input: None,
            reviews: &reviews_vec[i],
        })
        .collect();
    let c0 = wal_commit_count(&batch_wave_path);
    let t0 = Instant::now();
    batch_wave.publish_judgment_wave(&wave_items).unwrap();
    let batch_wave_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let batch_wave_commits = wal_commit_count(&batch_wave_path) - c0;
    assert_eq!(single_wave_commits, 2 * n);
    assert_eq!(batch_wave_commits, 1);

    eprintln!(
        "disk benchmark (N={n}, WAL + synchronous=FULL):\n\
         - moves: single={single_moves_ms:.2}ms ({single_moves_commits} commits) vs batch={batch_moves_ms:.2}ms ({batch_moves_commits} commits) -> {:.1}x\n\
         - reconcile: single={single_rec_ms:.2}ms ({single_rec_commits} commits) vs batch={batch_rec_ms:.2}ms ({batch_rec_commits} commits) -> {:.1}x\n\
         - sync_wave: single={single_wave_ms:.2}ms ({single_wave_commits} commits) vs batch={batch_wave_ms:.2}ms ({batch_wave_commits} commits) -> {:.1}x",
        single_moves_ms / batch_moves_ms,
        single_rec_ms / batch_rec_ms,
        single_wave_ms / batch_wave_ms,
    );
}

#[test]
fn batched_verdicts_and_hands_off_keys_match_single_key_lookups() {
    let store = SqliteStore::in_memory().unwrap();

    // Empty inputs return empty collections immediately.
    assert!(store.verdicts(&[]).unwrap().is_empty());
    assert!(store.hands_off_keys(&[]).unwrap().is_empty());

    // Populate > 500 keys (1,250 keys) with historical verdict rows, missing keys, and hands-off flags.
    let total = 1_250usize;
    let mut query_keys = Vec::with_capacity(total + 200);
    for i in 0..total {
        let k = MailKey(format!("mail-{i:04}@example.com"));
        query_keys.push(k.clone());
        if i % 7 == 0 {
            // Duplicate keys in input should be deduplicated cleanly.
            query_keys.push(k.clone());
        }
        if i % 5 == 0 {
            // Leave every 5th key missing from verdicts.
            continue;
        }
        let first = Verdict {
            score: None,
            key: k.clone(),
            body: VerdictBody::Unjudgeable {
                error: format!("old-{i}"),
                fail_count: 1,
                retry_after: i as i64,
            },
            model: "m1".into(),
            policy: "p1".into(),
            at: 100 + i as i64,
        };
        store.put_verdict(&first).unwrap();
        if i % 3 == 0 {
            // Write a newer historical verdict row to verify MAX(id) picks the latest.
            let latest = Verdict {
                score: Some(0.42),
                key: k.clone(),
                body: VerdictBody::Judged {
                    kind: Kind::Reference,
                    folder: Some("Work".into()),
                    content_class: "general".into(),
                    suggest_delete: false,
                    next_step: format!("latest-{i}"),
                    deadline: None,
                    events: vec![],
                    attachment_unread: false,
                },
                model: "m2".into(),
                policy: "p2".into(),
                at: 200 + i as i64,
            };
            store.put_verdict(&latest).unwrap();
        }
        if i % 4 == 0 {
            store.set_hands_off(&k, 500 + i as i64).unwrap();
        }
    }
    // Also mark a key hands-off that has no verdict.
    let no_verdict_ho = MailKey("mail-0005@example.com".into());
    store.set_hands_off(&no_verdict_ho, 999).unwrap();
    // Add an unqueried hands-off key and verdict to ensure results are strictly filtered to `keys`.
    let outside = MailKey("outside@example.com".into());
    store.set_hands_off(&outside, 1000).unwrap();
    store
        .put_verdict(&Verdict {
            score: Some(0.9),
            key: outside.clone(),
            body: VerdictBody::Unjudgeable {
                error: "outside".into(),
                fail_count: 1,
                retry_after: 1,
            },
            model: "m".into(),
            policy: "p".into(),
            at: 1,
        })
        .unwrap();

    let batched_verdicts = store.verdicts(&query_keys).unwrap();
    let batched_hands_off = store.hands_off_keys(&query_keys).unwrap();

    // Verify exact parity with single-key lookups.
    let mut expected_verdicts = std::collections::HashMap::new();
    let mut expected_hands_off = std::collections::HashSet::new();
    for k in &query_keys {
        if let Some(v) = store.verdict(k).unwrap() {
            expected_verdicts.insert(k.clone(), v);
        }
        if store.is_hands_off(k).unwrap() {
            expected_hands_off.insert(k.clone());
        }
    }
    assert_eq!(batched_verdicts, expected_verdicts);
    assert_eq!(batched_hands_off, expected_hands_off);
    assert!(!batched_verdicts.contains_key(&outside));
    assert!(!batched_hands_off.contains(&outside));
    assert!(batched_hands_off.contains(&no_verdict_ho));

    // Verify Store trait default fallback produces identical results.
    struct FallbackBatchStore<'a>(&'a SqliteStore);
    impl Store for FallbackBatchStore<'_> {
        fn matter_deliveries(&self) -> anyhow_free::Result<Vec<matter::Delivery>> {
            self.0.matter_deliveries()
        }
        fn claim_matter_delivery(&self, id: &str, space: &str) -> anyhow_free::Result<bool> {
            self.0.claim_matter_delivery(id, space)
        }
        fn finish_matter_delivery(
            &self,
            delivery: &matter::Delivery,
            space: &str,
            pointer: &str,
        ) -> anyhow_free::Result<()> {
            self.0.finish_matter_delivery(delivery, space, pointer)
        }
        fn publish_judgment(
            &self,
            verdict: &Verdict,
            input: Option<&Message>,
        ) -> anyhow_free::Result<()> {
            self.0.publish_judgment(verdict, input)
        }
        fn matter_mail_location(&self, key: &MailKey) -> anyhow_free::Result<Option<MoveRecord>> {
            self.0.matter_mail_location(key)
        }
        fn matter_inputs(&self) -> anyhow_free::Result<Vec<MatterInput>> {
            self.0.matter_inputs()
        }
        fn finish_matter_mail(&self, key: &MailKey) -> anyhow_free::Result<()> {
            self.0.finish_matter_mail(key)
        }
        fn commit_matter_changes(
            &self,
            uid: &str,
            record: Option<&matter::Record>,
            change: &calendar::CalendarChange,
            settled: &[i64],
        ) -> anyhow_free::Result<calendar::CalendarChange> {
            self.0.commit_matter_changes(uid, record, change, settled)
        }
        fn matters(&self) -> anyhow_free::Result<Vec<matter::Record>> {
            self.0.matters()
        }
        fn matter_census(&self) -> anyhow_free::Result<matter::MatterCensus> {
            self.0.matter_census()
        }
        fn publish_matter_census(
            &self,
            records: &[matter::Record],
            calendars: &std::collections::BTreeSet<String>,
        ) -> anyhow_free::Result<()> {
            self.0.publish_matter_census(records, calendars)
        }
        fn confirm_matter_step(
            &self,
            change: &calendar::CalendarChange,
        ) -> anyhow_free::Result<()> {
            self.0.confirm_matter_step(change)
        }
        fn mem_lock(&self) -> anyhow_free::Result<Box<dyn Send>> {
            self.0.mem_lock()
        }
        fn changes(
            &self,
            set_id: Option<&str>,
            subject: &str,
        ) -> anyhow_free::Result<Vec<ChangeRecord>> {
            self.0.changes(set_id, subject)
        }
        fn sent_header(&self, key: &MailKey) -> anyhow_free::Result<Option<Message>> {
            self.0.sent_header(key)
        }
        fn cache_sent_header(&self, header: &Message) -> anyhow_free::Result<()> {
            self.0.cache_sent_header(header)
        }
        fn has_sent_receipt(&self, uid: &str, key: &MailKey) -> anyhow_free::Result<bool> {
            self.0.has_sent_receipt(uid, key)
        }
        fn close_set(&self, set: &str, subject: &str, at: i64) -> anyhow_free::Result<()> {
            self.0.close_set(set, subject, at)
        }
        fn set_is_closed(&self, set: &str) -> anyhow_free::Result<bool> {
            self.0.set_is_closed(set)
        }
        fn insert_outbox(&self, record: &OutboxRecord) -> anyhow_free::Result<()> {
            self.0.insert_outbox(record)
        }
        fn replace_pending_mail(
            &self,
            original: &str,
            token_hash: &[u8],
            now: i64,
            record: &OutboxRecord,
        ) -> anyhow_free::Result<()> {
            self.0
                .replace_pending_mail(original, token_hash, now, record)
        }
        fn outbox(&self, id: &str) -> anyhow_free::Result<Option<OutboxRecord>> {
            self.0.outbox(id)
        }
        fn list_outbox(
            &self,
            set_id: Option<&str>,
            subject: &str,
        ) -> anyhow_free::Result<Vec<OutboxRecord>> {
            self.0.list_outbox(set_id, subject)
        }
        fn claim_outbox(
            &self,
            id: &str,
            subject: &str,
            token_hash: &[u8],
            now: i64,
            state: OutboxState,
        ) -> anyhow_free::Result<bool> {
            self.0.claim_outbox(id, subject, token_hash, now, state)
        }
        fn finish_outbox(
            &self,
            id: &str,
            expected: OutboxState,
            state: OutboxState,
            backend_id: Option<&str>,
            result: Option<&str>,
        ) -> anyhow_free::Result<()> {
            self.0
                .finish_outbox(id, expected, state, backend_id, result)
        }
        fn begin_calendar(&self, change: &calendar::CalendarChange) -> anyhow_free::Result<i64> {
            self.0.begin_calendar(change)
        }
        fn finish_calendar(&self, change: &calendar::CalendarChange) -> anyhow_free::Result<()> {
            self.0.finish_calendar(change)
        }
        fn calendar_change(
            &self,
            id: i64,
        ) -> anyhow_free::Result<Option<calendar::CalendarChange>> {
            self.0.calendar_change(id)
        }
        fn calendar_changes(&self) -> anyhow_free::Result<Vec<calendar::CalendarChange>> {
            self.0.calendar_changes()
        }
        fn get_setting(&self, key: &str) -> anyhow_free::Result<Option<String>> {
            self.0.get_setting(key)
        }
        fn put_setting(&self, key: &str, value: &str) -> anyhow_free::Result<()> {
            self.0.put_setting(key, value)
        }
        fn verdict(&self, key: &MailKey) -> anyhow_free::Result<Option<Verdict>> {
            self.0.verdict(key)
        }
        fn put_verdict(&self, v: &Verdict) -> anyhow_free::Result<()> {
            self.0.put_verdict(v)
        }
        fn unjudgeable(&self) -> anyhow_free::Result<Vec<Verdict>> {
            self.0.unjudgeable()
        }
        fn begin_move(
            &self,
            intent: MoveIntent<'_>,
            reverses: Option<i64>,
        ) -> anyhow_free::Result<i64> {
            self.0.begin_move(intent, reverses)
        }
        fn finish_move(&self, id: i64, state: MoveState) -> anyhow_free::Result<()> {
            self.0.finish_move(id, state)
        }
        fn record_rejected(&self, intent: MoveIntent<'_>) -> anyhow_free::Result<i64> {
            self.0.record_rejected(intent)
        }
        fn open_intents(&self) -> anyhow_free::Result<Vec<MoveRecord>> {
            self.0.open_intents()
        }
        fn get_move(&self, id: i64) -> anyhow_free::Result<Option<MoveRecord>> {
            self.0.get_move(id)
        }
        fn last_move(&self, key: &MailKey) -> anyhow_free::Result<Option<MoveRecord>> {
            self.0.last_move(key)
        }
        fn recent_moves(&self, limit: usize) -> anyhow_free::Result<Vec<MoveRecord>> {
            self.0.recent_moves(limit)
        }
        fn set_hands_off(&self, key: &MailKey, at: i64) -> anyhow_free::Result<()> {
            self.0.set_hands_off(key, at)
        }
        fn is_hands_off(&self, key: &MailKey) -> anyhow_free::Result<bool> {
            self.0.is_hands_off(key)
        }
        fn recent_corrections(&self, k: usize) -> anyhow_free::Result<Vec<Correction>> {
            self.0.recent_corrections(k)
        }
        fn lock(&self) -> anyhow_free::Result<Box<dyn Send>> {
            self.0.lock()
        }
    }
    let fallback = FallbackBatchStore(&store);
    assert_eq!(fallback.verdicts(&query_keys).unwrap(), expected_verdicts);
    assert_eq!(
        fallback.hands_off_keys(&query_keys).unwrap(),
        expected_hands_off
    );
}

#[test]
fn batched_verdicts_and_hands_off_query_plans_use_indexes() {
    let store = SqliteStore::in_memory().unwrap();

    let verdicts_plan = query_plan(
        &store,
        &super::verdicts_sql(3),
        rusqlite::params!["k1", "k2", "k3"],
    );
    let verdicts_text = verdicts_plan.join("\n");
    assert!(
        verdicts_text.contains("USING COVERING INDEX verdict_key"),
        "expected verdict_key covering index in plan:\n{verdicts_text}"
    );
    assert!(
        verdicts_text.contains("USING INTEGER PRIMARY KEY"),
        "expected primary key lookup on verdicts in plan:\n{verdicts_text}"
    );
    assert!(
        !verdicts_text.contains("SCAN verdicts"),
        "unexpected full table scan on verdicts:\n{verdicts_text}"
    );
    assert!(
        !verdicts_text.contains("USE TEMP B-TREE"),
        "unexpected temp B-tree in verdicts plan:\n{verdicts_text}"
    );

    let hands_off_plan = query_plan(
        &store,
        &super::hands_off_keys_sql(3),
        rusqlite::params!["k1", "k2", "k3"],
    );
    let hands_off_text = hands_off_plan.join("\n");
    assert!(
        hands_off_text.contains("sqlite_autoindex_hands_off_1"),
        "expected hands_off primary key index in plan:\n{hands_off_text}"
    );
    assert!(
        !hands_off_text.contains("SCAN hands_off"),
        "unexpected full table scan on hands_off:\n{hands_off_text}"
    );
    assert!(
        !hands_off_text.contains("USE TEMP B-TREE"),
        "unexpected temp B-tree in hands_off plan:\n{hands_off_text}"
    );
}
