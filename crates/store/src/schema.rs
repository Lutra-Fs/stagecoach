//! The on-disk format, compatible v1 extensions, and checks used by read-only opens.
use super::{err, Result};
use rusqlite::{params, Connection, Transaction};

pub(super) const ORDERED_V1_SCHEMA: &str = "
CREATE TABLE verdicts (id INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL, body TEXT NOT NULL);
CREATE INDEX verdict_key ON verdicts(key, id);
CREATE TABLE moves (
    id INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL, source TEXT NOT NULL,
    destination TEXT NOT NULL, via TEXT NOT NULL, state TEXT NOT NULL,
    undone_by INTEGER, at INTEGER NOT NULL, reverses INTEGER, verdict_id INTEGER, set_id TEXT NOT NULL, label TEXT, seq INTEGER NOT NULL);
CREATE INDEX move_set ON moves(set_id, id);
CREATE INDEX move_key ON moves(key, id);
CREATE TABLE hands_off (key TEXT PRIMARY KEY, at INTEGER NOT NULL);
CREATE TABLE settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);
CREATE TABLE calendar_changes (id INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT NOT NULL, finished INTEGER NOT NULL DEFAULT 0, reverses INTEGER, set_id TEXT, at INTEGER NOT NULL DEFAULT (unixepoch()), seq INTEGER NOT NULL);
CREATE INDEX calendar_set ON calendar_changes(set_id, id);
-- The stored outbox states are exactly the typed enum's storable members;
-- `expired` is never stored (a lapsed pending row is expired on read).
CREATE TABLE outbox (id TEXT PRIMARY KEY, set_id TEXT NOT NULL, subject TEXT NOT NULL,
    kind TEXT NOT NULL, state TEXT NOT NULL CHECK (state IN
    ('pending','sending','confirmed','unverified','discarded','rejected',
     'saving','saved','deleting','deleted')),
    payload TEXT NOT NULL, backend_id TEXT,
    token_hash BLOB, expires INTEGER NOT NULL, result TEXT, at INTEGER NOT NULL, seq INTEGER NOT NULL);
CREATE INDEX outbox_set ON outbox(set_id, subject);
CREATE TABLE change_seq (slot INTEGER PRIMARY KEY CHECK (slot=0), next INTEGER NOT NULL);
INSERT INTO change_seq (slot, next) VALUES (0, 1);
PRAGMA user_version=1;
";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Layout {
    OrderedV1,
    QueueV2,
}

pub(super) fn check_version(db: &Connection) -> Result<Layout> {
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
    if !matches!(version, 1 | 2) || legacy {
        return Err(err(format!(
            "unsupported database schema version {version}; recreate the database"
        )));
    }
    // Same version number, older shape (before change sets were ordered by one global
    // sequence): the undo walk reads that ordering, so refuse rather than guess.
    let unordered: bool = db
        .query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sqlite_master WHERE name='change_seq')",
            [],
            |r| r.get(0),
        )
        .map_err(err)?;
    if unordered {
        return Err(err(
            "database predates ordered change sets; recreate the database",
        ));
    }
    if version == 2 {
        db.prepare("SELECT id, key, message, verdict, set_id FROM deferred_matter_mails LIMIT 0")
            .map_err(|_| err("invalid version 2 matter queue; inspect the original backup"))?;
        db.prepare("SELECT set_id,actor,closed_at FROM closed_sets LIMIT 0")
            .map_err(|_| err("invalid version 2 closure registry; inspect the original backup"))?;
        db.prepare("SELECT move_id,body FROM move_verdicts LIMIT 0")
            .map_err(|_| {
                err("invalid version 2 correction evidence; inspect the original backup")
            })?;
        db.prepare("SELECT event_id,uid FROM matter_imports LIMIT 0")
            .map_err(err)?;
        db.prepare("SELECT uid,mail_key FROM matter_sent_receipts LIMIT 0")
            .map_err(err)?;
        db.prepare("SELECT id,mail_key,header FROM sent_headers LIMIT 0")
            .map_err(err)?;
        return Ok(Layout::QueueV2);
    }
    Ok(Layout::OrderedV1)
}

pub(super) fn has_column(db: &Connection, table: &str, column: &str) -> Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)",
        params![table, column],
        |r| r.get(0),
    )
    .map_err(err)
}
pub(super) fn initialize(tx: &Transaction<'_>) -> Result<Layout> {
    let version: i64 = tx
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(err)?;
    let empty: bool = tx
        .query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table')",
            [],
            |r| r.get(0),
        )
        .map_err(err)?;
    let layout = if version == 0 && empty {
        tx.execute_batch(ORDERED_V1_SCHEMA).map_err(err)?;
        Layout::OrderedV1
    } else {
        check_version(tx)?
    };
    if layout == Layout::QueueV2 {
        return Ok(layout);
    }
    tx.execute_batch(
        "
    CREATE TABLE IF NOT EXISTS matter_deliveries (
        id TEXT PRIMARY KEY, uid TEXT NOT NULL, outcome TEXT NOT NULL,
        receipt INTEGER, space TEXT, pointer TEXT, withdrawn INTEGER NOT NULL DEFAULT 0,
        finished INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE IF NOT EXISTS matters (
        uid TEXT PRIMARY KEY NOT NULL, calendar TEXT NOT NULL,
        kind TEXT NOT NULL CHECK(kind IN ('user_action','waiting')),
        state TEXT NOT NULL CHECK(state IN ('open','done','cancelled')),
        open_question TEXT, mem_pointer TEXT);
    CREATE TABLE IF NOT EXISTS matter_keys (
        key TEXT PRIMARY KEY NOT NULL, uid TEXT NOT NULL REFERENCES matters(uid));
    CREATE TABLE IF NOT EXISTS matter_mails (
        mail_key TEXT PRIMARY KEY NOT NULL, uid TEXT NOT NULL REFERENCES matters(uid),
        message_id TEXT UNIQUE, ask TEXT, sent_at TEXT, sender_domain TEXT);
    CREATE INDEX IF NOT EXISTS matter_mail_uid ON matter_mails(uid);
",
    )
    .map_err(err)?;
    for (table, column) in [
        ("matters", "cache"),
        ("verdicts", "matter_input"),
        ("verdicts", "matter_set"),
    ] {
        if !has_column(tx, table, column)? {
            tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))
                .map_err(err)?;
        }
    }
    tx.execute_batch("CREATE INDEX IF NOT EXISTS pending_matter_inputs ON verdicts(id) WHERE matter_input IS NOT NULL").map_err(err)?;
    Ok(layout)
}

impl Layout {
    pub(super) fn install_views(self, db: &Connection) -> Result<()> {
        if self == Layout::OrderedV1 {
            db.execute_batch(
                "CREATE TEMP VIEW closed_sets AS
                SELECT set_id,subject AS actor,at AS closed_at FROM main.outbox WHERE kind='set';
                CREATE TEMP VIEW move_verdicts AS
                SELECT m.id AS move_id,v.body FROM main.moves m JOIN main.verdicts v ON v.id=m.verdict_id",
            )
            .map_err(err)?;
        }
        Ok(())
    }

    pub(super) fn finish_input_sql(self) -> &'static str {
        match self {
            Layout::OrderedV1 => {
                "UPDATE verdicts SET matter_input=NULL WHERE key=? AND matter_input IS NOT NULL"
            }
            Layout::QueueV2 => "DELETE FROM deferred_matter_mails WHERE key=?",
        }
    }
}
