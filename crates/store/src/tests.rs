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
        for (name, expected) in [("cache_size", -1024), ("mmap_size", 0), ("user_version", 2)] {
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
