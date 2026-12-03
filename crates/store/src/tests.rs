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
        2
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
        .contains("preserve the database"));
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
            assert!(result.err().unwrap().0.contains("preserve the database"));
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
fn read_only_cannot_change_source_state_or_create_missing_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("snapshot.db");
    drop(SqliteStore::open_read_only(&path).unwrap());
    assert!(!path.exists());
    let key = key();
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
fn unsupported_versions_refuse_read_and_write_without_migration() {
    for version in [0, 3, 4, 5, 99] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE old_state(value TEXT); INSERT INTO old_state VALUES ('keep');",
        )
        .unwrap();
        db.pragma_update(None, "user_version", version).unwrap();
        for result in [SqliteStore::open(&path), SqliteStore::open_read_only(&path)] {
            assert!(result.err().unwrap().0.contains("preserve the database"));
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
            message.contains("db-upgrade"),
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
fn offline_upgrade_refuses_overwrite_and_rejects_a_poisoned_queue() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.db");
    let target = dir.path().join("target.db");
    let db = crate::upgrade::fixture(&source);
    db.execute("INSERT INTO settings VALUES('keep','evidence')", [])
        .unwrap();
    std::fs::write(&target, b"existing").unwrap();
    assert!(crate::db_upgrade(&source, &target).is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"existing");
    std::fs::remove_file(&target).unwrap();
    db.execute(
        "INSERT INTO verdicts(key,body,matter_input) VALUES('key','{}','bad')",
        [],
    )
    .unwrap();
    assert!(crate::db_upgrade(&source, &target).is_err());
    assert!(!target.exists());
    assert_eq!(
        db.query_row("SELECT matter_input FROM verdicts", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "bad"
    );
}

#[test]
fn offline_upgrade_requires_ordered_protective_history() {
    for damage in ["DROP TABLE moves", "DELETE FROM change_seq"] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("v1");
        let target = dir.path().join("v2");
        let db = crate::upgrade::fixture(&source);
        db.execute_batch(damage).unwrap();
        assert!(crate::db_upgrade(&source, &target).is_err(), "{damage}");
        assert!(!target.exists());
    }
}

#[test]
fn offline_upgrade_preserves_corrections_and_hands_off() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("v1");
    let target = dir.path().join("v2");
    let original = SqliteStore::in_memory().unwrap();
    store_contract(&original);
    let corrections = original.recent_corrections(10).unwrap();
    let moves = original.recent_moves(10).unwrap();
    let db = crate::upgrade::fixture(&source);
    // Copy only historical v1 columns from the synthetic current fixture.
    let current = original.db().unwrap();
    for table in ["verdicts", "moves", "hands_off", "settings", "change_seq"] {
        let columns = if table == "verdicts" {
            "id,key,body"
        } else {
            "*"
        };
        let mut stmt = current
            .prepare(&format!("SELECT {columns} FROM {table}"))
            .unwrap();
        let count = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        db.execute(&format!("DELETE FROM {table}"), []).unwrap();
        while let Some(row) = rows.next().unwrap() {
            let values: Vec<rusqlite::types::Value> =
                (0..count).map(|i| row.get(i).unwrap()).collect();
            let cols = if table == "verdicts" {
                "(id,key,body)"
            } else {
                ""
            };
            db.execute(
                &format!(
                    "INSERT INTO {table}{cols} VALUES ({})",
                    vec!["?"; count].join(",")
                ),
                rusqlite::params_from_iter(values),
            )
            .unwrap();
        }
    }
    crate::db_upgrade(&source, &target).unwrap();
    let copy = SqliteStore::open_read_only(&target).unwrap();
    assert_eq!(copy.recent_corrections(10).unwrap(), corrections);
    assert_eq!(copy.recent_moves(10).unwrap(), moves);
    assert!(copy.is_hands_off(&key()).unwrap());
    let writer = SqliteStore::open(&target).unwrap();
    let next = writer
        .begin_move(&key(), INBOX, ARCHIVE, "mcp", 50, None, None, None)
        .unwrap();
    writer.finish_move(next, MoveState::Executed).unwrap();
    let before = copy.recent_corrections(10).unwrap();
    assert_eq!(before.len(), corrections.len() + 1);
    writer
        .db()
        .unwrap()
        .execute("DELETE FROM verdicts", [])
        .unwrap();
    assert!(copy.verdict(&key()).unwrap().is_none());
    assert_eq!(copy.recent_corrections(10).unwrap(), before);
}

#[test]
fn upgraded_set_closures_preserve_pending_tokens_and_subject_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("v1");
    let target = dir.path().join("v2");
    let old = crate::upgrade::fixture(&source);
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
    old.execute_batch("INSERT INTO outbox VALUES('pending','closed','owner','send','pending','private draft',NULL,x'03',7,NULL,0,1);
        INSERT INTO outbox VALUES('set-closed','closed','owner','set','discarded','',NULL,NULL,0,NULL,2,2);
        UPDATE change_seq SET next=3;").unwrap();
    crate::db_upgrade(&source, &target).unwrap();
    let copy = SqliteStore::open(&target).unwrap();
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
    assert_eq!(
        old.query_row("SELECT state FROM outbox WHERE id='pending'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "pending"
    );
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
fn upgrade_preserves_import_and_sent_receipts_with_unicode_and_delimiters() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("v1");
    let dst = dir.path().join("v2");
    let old = crate::upgrade::fixture(&src);
    old.execute_batch("INSERT INTO settings VALUES ('matters.sent.applied.4:收:a:b.','applied'), ('matters.imported.event.导入.1','收:'), ('matters.imported.eventual','keep');").unwrap();
    crate::db_upgrade(&src, &dst).unwrap();
    {
        let store = SqliteStore::open_read_only(&dst).unwrap();
        assert!(store
            .has_sent_receipt("收:", &MailKey("a:b.".into()))
            .unwrap());
        assert!(!store
            .has_sent_receipt("收", &MailKey(":a:b.".into()))
            .unwrap());
        assert!(store.imported_event("导入.1").unwrap());
        assert_eq!(
            store
                .get_setting("matters.imported.eventual")
                .unwrap()
                .as_deref(),
            Some("keep")
        );
    }
}

#[test]
fn v2_sent_header_cache_is_bounded_and_separate_from_reply_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("v1");
    let dst = dir.path().join("v2");
    let old = crate::upgrade::fixture(&src);
    let mut header:Message=serde_json::from_value(serde_json::json!({
        "envelope":{"key":"old","at":{"id":"1","folder":"Sent"},"from_name":"Owner","from_addr":"owner@example.test",
        "subject":"Reply","date":"2026-02-01","seen":true,"flagged":false,"has_attachment":false},
        "body_text":"private body","attachments":[],"references":["thread"]})).unwrap();
    old.execute(
        "INSERT INTO settings VALUES('matters.sent.header.old',?)",
        [serde_json::to_string(&header).unwrap()],
    )
    .unwrap();
    old.execute(
        "INSERT INTO settings VALUES('matters.sent.applied.3:uidold','applied')",
        [],
    )
    .unwrap();
    crate::db_upgrade(&src, &dst).unwrap();
    let copy = SqliteStore::open(&dst).unwrap();
    assert!(copy.cache_sent_header(&header).is_err());
    header.body_text.clear();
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
fn offline_upgrade_refuses_active_operation_and_memory_delivery_locks() {
    use fs2::FileExt;
    for suffix in [".lock", ".mem.lock"] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("old.db");
        let target = dir.path().join("new.db");
        let db = crate::upgrade::fixture(&source);
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        let lock = std::fs::File::create(dir.path().join(format!("old.db{suffix}"))).unwrap();
        lock.lock_exclusive().unwrap();
        let error = crate::db_upgrade(&source, &target).unwrap_err();
        assert!(error.0.contains("stop writers"), "{error:?}");
        assert!(!target.exists());
        FileExt::unlock(&lock).unwrap();
        crate::db_upgrade(&source, &target).unwrap();
        assert!(SqliteStore::open(&target).is_ok());
    }
}

#[test]
fn offline_upgrade_recovers_pending_messages_after_cache_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("old.db");
    let target = dir.path().join("new.db");
    let db = crate::upgrade::fixture(&source);
    let message: Message = serde_json::from_value(serde_json::json!({
        "envelope":{"key":"test@example.com","at":{"id":"1","folder":"Inbox"},"from_name":"Sender","from_addr":"sender@example.test",
        "subject":"Pending","date":"2026-12-01","seen":true,"flagged":false,"has_attachment":false},
        "body_text":"Evidence","attachments":[],"references":[]})).unwrap();
    let v = verdict();
    db.execute(
        "INSERT INTO verdicts(key,body,matter_input,matter_set) VALUES(?,?,?,?)",
        rusqlite::params![
            v.key.0,
            serde_json::to_string(&v).unwrap(),
            serde_json::to_string(&message).unwrap(),
            "source-set"
        ],
    )
    .unwrap();
    crate::db_upgrade(&source, &target).unwrap();
    let store = SqliteStore::open(&target).unwrap();
    store
        .db()
        .unwrap()
        .execute("DELETE FROM verdicts", [])
        .unwrap();
    drop(store);
    let reopened = SqliteStore::open(&target).unwrap();
    assert_eq!(
        reopened.matter_inputs().unwrap(),
        vec![(message, v, Some("source-set".into()))]
    );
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
