//! Explicit copy-only upgrade of the ordered v1 store.
use super::{decode, encode, err, schema, write_transaction, Result};
use fs2::FileExt;
use rusqlite::{backup::Backup, params, Connection, OpenFlags, Transaction};
use stagecoach_types::Message;
mod legacy;
mod normalize;
use std::{fs::File, path::Path};

/// Create a private, consistent v2 copy. Operators switch configuration separately
/// with writers stopped. Source and existing destinations are never replaced.
pub fn db_upgrade(source: &Path, destination: &Path) -> Result<()> {
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = destination
        .file_name()
        .ok_or_else(|| err("choose a new database filename"))?;
    if ["-wal", "-shm", "-journal", ".lock"]
        .iter()
        .any(|suffix| name.as_encoded_bytes().ends_with(suffix.as_bytes()))
    {
        return Err(err("choose a database filename outside the reserved SQLite sidecar and operation lock names"));
    }
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut path = destination.as_os_str().to_owned();
        path.push(suffix);
        if Path::new(&path).symlink_metadata().is_ok() {
            return Err(err(
                "destination or SQLite sidecar already exists; choose a fresh database path",
            ));
        }
    }
    let canonical = source.canonicalize().map_err(err)?;
    let mut locks = Vec::new();
    for suffix in [".lock", ".mem.lock"] {
        let mut path = canonical.as_os_str().to_owned();
        path.push(suffix);
        match File::open(&path) {
            Ok(lock) => {
                FileExt::try_lock_shared(&lock).map_err(|_| {
                    err("database is busy; stop writers and retry the offline upgrade")
                })?;
                locks.push(lock);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(err(e)),
        }
    }
    let original =
        Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
    let file = tempfile::NamedTempFile::new_in(parent).map_err(err)?;
    let mut copy = Connection::open(file.path()).map_err(err)?;
    {
        let backup = Backup::new(&original, &mut copy).map_err(err)?;
        // One snapshot attempt; a locked source can be retried by the operator.
        if !matches!(
            backup.step(-1).map_err(err)?,
            rusqlite::backup::StepResult::Done
        ) {
            return Err(err(
                "database is busy; stop writers and retry the offline upgrade",
            ));
        }
    }
    legacy::check(&copy)?;
    validate_v1_shape(&copy)?;
    copy.pragma_update(None, "journal_mode", "DELETE")
        .map_err(err)?;
    let tx = write_transaction(&mut copy)?;
    legacy::extend(&tx)?;
    tx.execute_batch(
        "
        CREATE TABLE deferred_matter_mails (
            id INTEGER PRIMARY KEY, key TEXT NOT NULL UNIQUE, message TEXT NOT NULL,
            verdict TEXT NOT NULL, set_id TEXT);
        INSERT INTO deferred_matter_mails(id,key,message,verdict,set_id)
            SELECT id,key,matter_input,body,matter_set FROM verdicts WHERE matter_input IS NOT NULL;
        DROP INDEX pending_matter_inputs;
        ALTER TABLE verdicts DROP COLUMN matter_input;
        ALTER TABLE verdicts DROP COLUMN matter_set;
        CREATE TABLE closed_sets(set_id TEXT PRIMARY KEY NOT NULL, actor TEXT NOT NULL, closed_at INTEGER NOT NULL);
        INSERT INTO closed_sets(set_id,actor,closed_at) SELECT set_id,subject,at FROM outbox WHERE kind='set';
        DELETE FROM outbox WHERE kind='set';
        CREATE TABLE move_verdicts(move_id INTEGER PRIMARY KEY REFERENCES moves(id), body TEXT NOT NULL);
        INSERT INTO move_verdicts SELECT m.id,v.body FROM moves m JOIN verdicts v ON v.id=m.verdict_id
            WHERE m.via IN ('cli','mcp');
        PRAGMA user_version=2;
    ",
    )
    .map_err(err)?;
    migrate_receipts(&tx)?;
    migrate_sent_headers(&tx)?;
    normalize::run(&tx)?;
    // A successful copy must be consumable without looking up the original mail.
    {
        let mut pending = tx
            .prepare("SELECT key,message,verdict FROM deferred_matter_mails")
            .map_err(err)?;
        let mut rows = pending.query([]).map_err(err)?;
        while let Some(row) = rows.next().map_err(err)? {
            let key: String = row.get(0).map_err(err)?;
            let message: stagecoach_types::Message = super::decode(row.get(1).map_err(err)?)?;
            let verdict: stagecoach_types::Verdict = super::decode(row.get(2).map_err(err)?)?;
            if key != message.envelope.key.0 || key != verdict.key.0 {
                return Err(err(
                    "pending matter input identity mismatch; inspect the v1 database",
                ));
            }
        }
    }
    let integrity: String = tx
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(err)?;
    let broken: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
            [],
            |r| r.get(0),
        )
        .map_err(err)?;
    if integrity != "ok" || broken {
        return Err(err(
            "database integrity check failed; inspect the v1 database",
        ));
    }
    schema::check_version(&tx)?;
    tx.commit().map_err(err)?;
    copy.close().map_err(|(_, e)| err(e))?;
    file.as_file().sync_all().map_err(err)?;
    file.persist_noclobber(destination).map_err(err)?;
    File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(err)?;
    Ok(())
}

/// Use the creation DDL as the authority for the required, ordered column prefix.
/// Legacy matter extensions can follow this prefix.
fn validate_v1_shape(copy: &Connection) -> Result<()> {
    let reference = Connection::open_in_memory().map_err(err)?;
    reference
        .execute_batch(legacy::ORDERED_V1_SCHEMA)
        .map_err(err)?;
    let mut columns = reference.prepare(
        "SELECT t.name,c.cid,c.name,c.type,c.pk FROM sqlite_schema t,pragma_table_info(t.name) c
         WHERE t.type='table' AND t.name NOT LIKE 'sqlite_%'").map_err(err)?;
    let mut expected = columns.query([]).map_err(err)?;
    let mut matches = copy
        .prepare(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1)
        WHERE cid=?2 AND name=?3 AND type=?4 COLLATE NOCASE AND pk=?5)",
        )
        .map_err(err)?;
    while let Some(row) = expected.next().map_err(err)? {
        let table: String = row.get(0).map_err(err)?;
        let column: String = row.get(2).map_err(err)?;
        let exists: bool = matches
            .query_row(
                rusqlite::params![
                    table,
                    row.get::<_, i64>(1).map_err(err)?,
                    column,
                    row.get::<_, String>(3).map_err(err)?,
                    row.get::<_, i64>(4).map_err(err)?
                ],
                |r| r.get(0),
            )
            .map_err(err)?;
        if !exists {
            return Err(err(format!(
                "invalid ordered v1 column {table}.{column}; inspect the original backup"
            )));
        }
    }
    let ordered: bool = copy.query_row("WITH seqs(n) AS (SELECT seq FROM moves UNION ALL
        SELECT seq FROM outbox UNION ALL SELECT seq FROM calendar_changes)
        SELECT (SELECT count(*) FROM change_seq)=1 AND EXISTS(SELECT 1 FROM change_seq WHERE slot=0 AND next >
        (SELECT coalesce(max(n),0) FROM seqs)) AND (SELECT count(DISTINCT n)=count(*) FROM seqs)", [], |r| r.get(0)).map_err(err)?;
    if !ordered {
        return Err(err("invalid change sequence; inspect the original backup"));
    }
    Ok(())
}

const IMPORT_PREFIX: &str = "matters.imported.event.";
const SENT_PREFIX: &str = "matters.sent.applied.";

/// Translate length-prefixed keys using UTF-8 byte offsets, as written by v1.
fn migrate_receipts(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    tx.execute_batch("CREATE TABLE matter_imports(event_id TEXT PRIMARY KEY NOT NULL, uid TEXT NOT NULL);
        CREATE TABLE matter_sent_receipts(uid TEXT NOT NULL, mail_key TEXT NOT NULL, PRIMARY KEY(uid,mail_key));").map_err(err)?;
    tx.execute("INSERT INTO matter_imports SELECT substr(key,length(?1)+1),value FROM settings WHERE key GLOB ?1 || '*'",
        [IMPORT_PREFIX]).map_err(err)?;
    let mut stmt = tx
        .prepare("SELECT substr(key,length(?1)+1), value FROM settings WHERE key GLOB ?1 || '*'")
        .map_err(err)?;
    let mut rows = stmt.query([SENT_PREFIX]).map_err(err)?;
    while let Some(row) = rows.next().map_err(err)? {
        let encoded: String = row.get(0).map_err(err)?;
        let value: String = row.get(1).map_err(err)?;
        let (uid, key) = encoded
            .split_once(':')
            .and_then(|(len, tail)| tail.split_at_checked(len.parse().ok()?))
            .ok_or_else(|| err("invalid v1 sent receipt key; inspect the original backup"))?;
        if value != "applied" {
            return Err(err(
                "invalid v1 sent receipt value; inspect the original backup",
            ));
        }
        tx.execute(
            "INSERT INTO matter_sent_receipts VALUES(?,?)",
            params![uid, key],
        )
        .map_err(err)?;
    }
    tx.execute(
        "DELETE FROM settings WHERE key GLOB ?1 || '*' OR key GLOB ?2 || '*'",
        params![IMPORT_PREFIX, SENT_PREFIX],
    )
    .map_err(err)?;
    Ok(())
}

fn migrate_sent_headers(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("CREATE TABLE sent_headers(id INTEGER PRIMARY KEY, mail_key TEXT NOT NULL UNIQUE, header TEXT NOT NULL);").map_err(err)?;
    // Keys outside the two most recently populated pages are disposable. Never copy message contents from a legacy cache.
    let mut stmt = tx
        .prepare(
            "SELECT mail_key,value FROM (SELECT rowid,substr(key,length(?1)+1) AS mail_key,value
        FROM settings WHERE key GLOB ?1 || '*' ORDER BY rowid DESC LIMIT ?2) ORDER BY rowid",
        )
        .map_err(err)?;
    let mut rows = stmt
        .query(params![
            "matters.sent.header.",
            stagecoach_types::SENT_PAGE_SIZE * 2
        ])
        .map_err(err)?;
    while let Some(row) = rows.next().map_err(err)? {
        let key: String = row.get(0).map_err(err)?;
        let mut header: Message = decode(row.get(1).map_err(err)?)?;
        if header.envelope.key.0 != key {
            return Err(err(
                "invalid v1 Sent header identity; inspect the original backup",
            ));
        }
        header.body_text.clear();
        header.attachments.clear();
        tx.execute(
            "INSERT INTO sent_headers(mail_key,header) VALUES(?,?)",
            params![key, encode(&header)?],
        )
        .map_err(err)?;
    }
    tx.execute(
        "DELETE FROM settings WHERE key GLOB ? || '*'",
        ["matters.sent.header."],
    )
    .map_err(err)?;
    Ok(())
}

#[cfg(test)]
pub(super) fn fixture(path: &Path) -> Connection {
    let mut db = Connection::open(path).unwrap();
    db.execute_batch(legacy::ORDERED_V1_SCHEMA).unwrap();
    let tx = db.transaction().unwrap();
    legacy::extend(&tx).unwrap();
    tx.commit().unwrap();
    db
}
