//! The single runtime database format. Older files require an explicit offline upgrade.
use super::{err, Result};
use rusqlite::{Connection, Transaction};

const SCHEMA: &str = "
CREATE TABLE verdicts (id INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL, body TEXT NOT NULL);
CREATE INDEX verdict_key ON verdicts(key, id);
CREATE TABLE moves (
    id INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL, source TEXT NOT NULL,
    destination TEXT NOT NULL, via TEXT NOT NULL, state TEXT NOT NULL,
    undone_by INTEGER, at INTEGER NOT NULL, reverses INTEGER, verdict_id INTEGER, set_id TEXT NOT NULL, label TEXT, seq INTEGER NOT NULL);
CREATE INDEX move_set ON moves(set_id, id);
CREATE INDEX move_key ON moves(key, id);
CREATE INDEX IF NOT EXISTS move_seq ON moves(seq DESC, set_id);
CREATE INDEX IF NOT EXISTS move_open_intents ON moves(id) WHERE state = '\"intent\"';
CREATE TABLE hands_off (key TEXT PRIMARY KEY, at INTEGER NOT NULL);
CREATE TABLE settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);
CREATE TABLE calendar_changes (id INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT NOT NULL, finished INTEGER NOT NULL DEFAULT 0, reverses INTEGER, set_id TEXT, at INTEGER NOT NULL DEFAULT (unixepoch()), seq INTEGER NOT NULL);
CREATE INDEX calendar_set ON calendar_changes(set_id, id);
CREATE INDEX IF NOT EXISTS calendar_seq ON calendar_changes(seq DESC, set_id) WHERE set_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS calendar_pending ON calendar_changes(id) WHERE (finished = 0 OR json_extract(body, '$.mutation.state') IS NOT 'applied') AND COALESCE(json_extract(body, '$.rejected'), 0) = 0;
CREATE INDEX IF NOT EXISTS calendar_create_uid ON calendar_changes(json_extract(body, '$.calendar'), json_extract(body, '$.proposed.event.uid'), id DESC) WHERE json_extract(body, '$.operation') = 'create' AND COALESCE(json_extract(body, '$.rejected'), 0) = 0;
CREATE INDEX IF NOT EXISTS calendar_transfer ON calendar_changes(id) WHERE json_extract(body, '$.transfer_matter') IS NOT NULL AND COALESCE(json_extract(body, '$.rejected'), 0) = 0;
CREATE INDEX IF NOT EXISTS calendar_todo_create ON calendar_changes(id) WHERE json_extract(body, '$.operation') = 'create' AND json_extract(body, '$.proposed.event.component') = 'todo' AND COALESCE(json_extract(body, '$.rejected'), 0) = 0;
CREATE INDEX IF NOT EXISTS calendar_applied_todo_update ON calendar_changes(json_extract(body, '$.mutation.event.uid'), json_extract(body, '$.mutation.event.revision'), id) WHERE json_extract(body, '$.operation') = 'update' AND COALESCE(json_extract(body, '$.rejected'), 0) = 0 AND json_extract(body, '$.undone_by') IS NULL AND json_extract(body, '$.mutation.state') = 'applied' AND json_extract(body, '$.mutation.event.component') = 'todo';
CREATE INDEX IF NOT EXISTS calendar_reverses ON calendar_changes(reverses) WHERE reverses IS NOT NULL;
-- The stored outbox states are exactly the typed enum's storable members;
-- `expired` is never stored (a lapsed pending row is expired on read).
CREATE TABLE outbox (id TEXT PRIMARY KEY, set_id TEXT NOT NULL, subject TEXT NOT NULL,
    kind TEXT NOT NULL, state TEXT NOT NULL CHECK (state IN
    ('pending','sending','confirmed','unverified','discarded','rejected',
     'saving','saved','deleting','deleted')),
    payload TEXT NOT NULL, backend_id TEXT,
    token_hash BLOB, expires INTEGER NOT NULL, result TEXT, at INTEGER NOT NULL, seq INTEGER NOT NULL);
CREATE INDEX outbox_set ON outbox(set_id, subject);
CREATE INDEX IF NOT EXISTS outbox_subject_pending ON outbox(subject, seq, expires) WHERE state = 'pending';
CREATE INDEX IF NOT EXISTS outbox_subject_seq ON outbox(subject, seq DESC, set_id);
CREATE TABLE change_seq (slot INTEGER PRIMARY KEY CHECK (slot=0), next INTEGER NOT NULL);
INSERT INTO change_seq (slot, next) VALUES (0, 1);


    CREATE TABLE IF NOT EXISTS matter_deliveries (
        id TEXT PRIMARY KEY, uid TEXT NOT NULL, outcome TEXT NOT NULL,
        receipt INTEGER, space TEXT, pointer TEXT, withdrawn INTEGER NOT NULL DEFAULT 0,
        finished INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE IF NOT EXISTS matters (
        uid TEXT PRIMARY KEY NOT NULL, calendar TEXT NOT NULL,
        kind TEXT NOT NULL CHECK(kind IN ('user_action','waiting')),
        state TEXT NOT NULL CHECK(state IN ('open','done','cancelled')),
        open_question TEXT, mem_pointer TEXT, cache TEXT);
    CREATE TABLE IF NOT EXISTS matter_keys (
        key TEXT PRIMARY KEY NOT NULL, uid TEXT NOT NULL REFERENCES matters(uid));
    CREATE INDEX IF NOT EXISTS matter_key_uid ON matter_keys(uid);
    CREATE TABLE IF NOT EXISTS matter_mails (
        mail_key TEXT PRIMARY KEY NOT NULL, uid TEXT NOT NULL REFERENCES matters(uid),
        message_id TEXT UNIQUE, ask TEXT, sent_at TEXT, sender_domain TEXT);
    CREATE INDEX IF NOT EXISTS matter_mail_uid ON matter_mails(uid);

CREATE TABLE deferred_matter_mails (
    id INTEGER PRIMARY KEY, key TEXT NOT NULL UNIQUE, message TEXT NOT NULL,
    verdict TEXT NOT NULL, set_id TEXT);
CREATE TABLE closed_sets(set_id TEXT PRIMARY KEY NOT NULL, actor TEXT NOT NULL, closed_at INTEGER NOT NULL);
CREATE TABLE move_verdicts(move_id INTEGER PRIMARY KEY REFERENCES moves(id), body TEXT NOT NULL);
CREATE TABLE matter_imports(event_id TEXT PRIMARY KEY NOT NULL, uid TEXT NOT NULL);
CREATE TABLE matter_sent_receipts(uid TEXT NOT NULL, mail_key TEXT NOT NULL, PRIMARY KEY(uid,mail_key));
CREATE TABLE sent_headers(id INTEGER PRIMARY KEY, mail_key TEXT NOT NULL UNIQUE, header TEXT NOT NULL);
PRAGMA user_version=2;
";

pub(super) fn check_version(db: &Connection) -> Result<()> {
    let version: i64 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(err)?;
    let legacy: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='schema_version')",
            [],
            |r| r.get(0),
        )
        .map_err(err)?;
    if version == 1 && !legacy {
        return Err(err("database requires offline migration; preserve the original and use the c4ce770 migration release as documented in README"));
    }
    if version != 2 || legacy {
        return Err(err(format!(
            "unsupported database schema version {version}; preserve the database and inspect its version before selecting an upgrade path"
        )));
    }
    db.prepare("SELECT id, key, message, verdict, set_id FROM deferred_matter_mails LIMIT 0")
        .map_err(|_| err("invalid version 2 matter queue; inspect the original backup"))?;
    db.prepare("SELECT set_id,actor,closed_at FROM closed_sets LIMIT 0")
        .map_err(|_| err("invalid version 2 closure registry; inspect the original backup"))?;
    db.prepare("SELECT move_id,body FROM move_verdicts LIMIT 0")
        .map_err(|_| err("invalid version 2 correction evidence; inspect the original backup"))?;
    db.prepare("SELECT event_id,uid FROM matter_imports LIMIT 0")
        .map_err(err)?;
    db.prepare("SELECT uid,mail_key FROM matter_sent_receipts LIMIT 0")
        .map_err(err)?;
    db.prepare("SELECT id,mail_key,header FROM sent_headers LIMIT 0")
        .map_err(err)?;

    db.prepare(
        "SELECT uid,calendar,kind,state,open_question,mem_pointer,cache FROM matters LIMIT 0",
    )
    .map_err(err)?;
    Ok(())
}
pub(super) fn initialize(tx: &Transaction<'_>) -> Result<()> {
    let empty: bool = tx
        .query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table')",
            [],
            |r| r.get(0),
        )
        .map_err(err)?;
    let version: i64 = tx
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(err)?;
    if empty && version == 0 {
        tx.execute_batch(SCHEMA).map_err(err)?;
    }
    check_version(tx)?;
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS outbox_subject_pending ON outbox(subject, seq, expires) WHERE state = 'pending';
         CREATE INDEX IF NOT EXISTS matter_key_uid ON matter_keys(uid);
         CREATE INDEX IF NOT EXISTS move_seq ON moves(seq DESC, set_id);
         CREATE INDEX IF NOT EXISTS move_open_intents ON moves(id) WHERE state = '\"intent\"';
         CREATE INDEX IF NOT EXISTS calendar_seq ON calendar_changes(seq DESC, set_id) WHERE set_id IS NOT NULL;
         CREATE INDEX IF NOT EXISTS calendar_pending ON calendar_changes(id) WHERE (finished = 0 OR json_extract(body, '$.mutation.state') IS NOT 'applied') AND COALESCE(json_extract(body, '$.rejected'), 0) = 0;
         CREATE INDEX IF NOT EXISTS calendar_create_uid ON calendar_changes(json_extract(body, '$.calendar'), json_extract(body, '$.proposed.event.uid'), id DESC) WHERE json_extract(body, '$.operation') = 'create' AND COALESCE(json_extract(body, '$.rejected'), 0) = 0;
         CREATE INDEX IF NOT EXISTS calendar_transfer ON calendar_changes(id) WHERE json_extract(body, '$.transfer_matter') IS NOT NULL AND COALESCE(json_extract(body, '$.rejected'), 0) = 0;
         CREATE INDEX IF NOT EXISTS calendar_todo_create ON calendar_changes(id) WHERE json_extract(body, '$.operation') = 'create' AND json_extract(body, '$.proposed.event.component') = 'todo' AND COALESCE(json_extract(body, '$.rejected'), 0) = 0;
         CREATE INDEX IF NOT EXISTS calendar_applied_todo_update ON calendar_changes(json_extract(body, '$.mutation.event.uid'), json_extract(body, '$.mutation.event.revision'), id) WHERE json_extract(body, '$.operation') = 'update' AND COALESCE(json_extract(body, '$.rejected'), 0) = 0 AND json_extract(body, '$.undone_by') IS NULL AND json_extract(body, '$.mutation.state') = 'applied' AND json_extract(body, '$.mutation.event.component') = 'todo';
         CREATE INDEX IF NOT EXISTS calendar_reverses ON calendar_changes(reverses) WHERE reverses IS NOT NULL;
         CREATE INDEX IF NOT EXISTS outbox_subject_seq ON outbox(subject, seq DESC, set_id);",
    )
    .map_err(err)?;
    Ok(())
}
