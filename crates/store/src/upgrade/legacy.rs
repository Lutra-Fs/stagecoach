//! Ordered v1 input format, used only by the offline upgrader.
use super::super::{err, Result};
use rusqlite::{params, Connection, Transaction};
pub(super) const ORDERED_V1_SCHEMA: &str = include_str!("ordered-v1.sql");

pub(super) fn extend(tx: &Transaction<'_>) -> Result<()> {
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
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)",
                params![table, column],
                |r| r.get(0),
            )
            .map_err(err)?;
        if !exists {
            tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))
                .map_err(err)?;
        }
    }
    tx.execute_batch("CREATE INDEX IF NOT EXISTS pending_matter_inputs ON verdicts(id) WHERE matter_input IS NOT NULL").map_err(err)?;
    Ok(())
}
pub(super) fn check(db: &Connection) -> Result<()> {
    let version: i64 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(err)?;
    if version != 1 {
        return Err(err("db-upgrade requires an ordered v1 database"));
    }
    Ok(())
}
