//! SQLite persistence, transaction boundaries and operation locks for Stagecoach.
pub use stagecoach_types::OutboxState;

use fs2::FileExt;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Serialize};
use stagecoach_types::{
    anyhow_free::{Result, StoreError},
    mail_event::{EventReview, EVENT_REVIEWS},
    *,
};
use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

mod matter_store;
mod schema;
mod sent_headers;
#[cfg(test)]
mod tests;

fn err(e: impl std::fmt::Display) -> StoreError {
    StoreError(e.to_string())
}
/// Validate both token claims (from Pending) and subsequent committed steps.
fn outbox_transition(from: OutboxState, to: OutboxState) -> Result<(OutboxState, OutboxState)> {
    use OutboxState::*;
    if !matches!(
        (from, to),
        (Saving, Saved)
            | (Saving, Unverified)
            | (Saved, Deleting)
            | (Deleting, Deleted)
            | (Deleting, Unverified)
            | (Pending, Discarded)
            | (Pending, Sending)
            | (Sending, Confirmed)
            | (Sending, Unverified)
            | (Sending, Rejected)
    ) {
        return Err(err(format!(
            "outbox state cannot move from {} to {}; inspect changes before retrying",
            from.as_str(),
            to.as_str()
        )));
    }
    Ok((from, to))
}
fn encode(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(err)
}
fn write_transaction(db: &mut Connection) -> Result<rusqlite::Transaction<'_>> {
    db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(err)
}

fn decode<T: DeserializeOwned>(value: String) -> Result<T> {
    serde_json::from_str(&value).map_err(err)
}

/// The event reviews waiting for the person, oldest first. Stored as one typed JSON value
/// under `EVENT_REVIEWS`, so no table is added to the version 2 format. A value that cannot be
/// read is an error: a review is never dropped because its storage looked odd.
pub fn event_reviews(store: &dyn Store) -> Result<Vec<EventReview>> {
    Ok(store
        .get_setting(EVENT_REVIEWS)?
        .map(decode)
        .transpose()?
        .unwrap_or_default())
}

/// Replace every event review. The caller holds the operation lock: reading, changing and
/// writing the list back is a multi-step update.
pub fn save_event_reviews(store: &dyn Store, reviews: &[EventReview]) -> Result<()> {
    store.put_setting(EVENT_REVIEWS, &encode(&reviews)?)
}
fn is_closed(db: &Connection, set: Option<&str>) -> Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM closed_sets WHERE set_id=?)",
        [set],
        |r| r.get(0),
    )
    .map_err(err)
}

fn require_open_set(tx: &rusqlite::Transaction, set: Option<&str>) -> Result<()> {
    if is_closed(tx, set)? {
        return Err(err("this change set was closed for undo"));
    }
    Ok(())
}

/// One global sequence for every protective change row, taken inside the same transaction as
/// the insert. `changes()` returns rows newest-first by it: that is the order they were made,
/// which is the order an undo walk reverses (wall-clock seconds cannot order a set whose
/// writes share a second, and row ids are not comparable across tables).
fn next_seq(tx: &rusqlite::Transaction<'_>) -> Result<i64> {
    next_seq_batch(tx, 1)
}

fn next_seq_batch(tx: &rusqlite::Transaction<'_>, count: usize) -> Result<i64> {
    let count = i64::try_from(count).map_err(err)?;
    let next: i64 = tx
        .query_row("SELECT next FROM change_seq WHERE slot=0", [], |r| r.get(0))
        .map_err(err)?;
    tx.execute("UPDATE change_seq SET next=next+? WHERE slot=0", [count])
        .map_err(err)?;
    Ok(next)
}

#[derive(Default)]
struct Gate {
    held: Mutex<bool>,
    ready: Condvar,
}
struct GateGuard(Arc<Gate>);
impl Drop for GateGuard {
    fn drop(&mut self) {
        *self.0.held.lock().unwrap_or_else(|e| e.into_inner()) = false;
        self.0.ready.notify_one();
    }
}
struct FileGuard(File);
impl Drop for FileGuard {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}

enum Lock {
    File(PathBuf),
    Memory(Arc<Gate>),
}

/// SQLite state with a sibling `.lock` file. Do not delete or replace that file
/// while any process is using this store.
pub struct SqliteStore {
    db: Mutex<Connection>,
    lock: Lock,
    mem_lock: Lock,
}

impl SqliteStore {
    /// Open existing state without migrating, copying, or writing it.
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            return Self::in_memory();
        }
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(err)?;
        db.execute_batch("PRAGMA cache_size=-8192; PRAGMA mmap_size=0;")
            .map_err(err)?;
        db.busy_timeout(Duration::from_secs(5)).map_err(err)?;
        schema::check_version(&db)?;
        Ok(Self {
            db: Mutex::new(db),
            mem_lock: Lock::Memory(Arc::new(Gate::default())),
            lock: Lock::Memory(Arc::new(Gate::default())),
        })
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if path == Path::new(":memory:") {
            return Self::in_memory();
        }
        let db = Connection::open(path).map_err(|e| {
            err(format!(
                "open {}: {e}; check directory permissions",
                path.display()
            ))
        })?;
        let canonical = path.canonicalize().map_err(err)?;
        let mut lock_path = canonical.into_os_string();
        lock_path.push(".lock");
        Self::initialize(db, Lock::File(lock_path.into()))
    }

    /// An isolated database with the same schema and operation locking as a file-backed store.
    pub fn in_memory() -> Result<Self> {
        Self::initialize(
            Connection::open_in_memory().map_err(err)?,
            Lock::Memory(Arc::new(Gate::default())),
        )
    }

    fn initialize(mut db: Connection, lock: Lock) -> Result<Self> {
        let populated: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table')",
                [],
                |r| r.get(0),
            )
            .map_err(err)?;
        if populated {
            schema::check_version(&db)?;
        }
        db.execute_batch("PRAGMA cache_size=-8192; PRAGMA mmap_size=0;")
            .map_err(err)?;
        db.busy_timeout(Duration::from_secs(5)).map_err(err)?;
        db.pragma_update(None, "journal_mode", "WAL").map_err(err)?;
        db.pragma_update(None, "synchronous", "FULL").map_err(err)?;
        let tx = write_transaction(&mut db)?;
        schema::initialize(&tx)?;
        tx.commit().map_err(err)?;

        Ok(Self {
            db: Mutex::new(db),
            mem_lock: match &lock {
                Lock::File(path) => Lock::File(path.with_extension("mem.lock")),
                Lock::Memory(_) => Lock::Memory(Arc::new(Gate::default())),
            },
            lock,
        })
    }

    fn db(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.db
            .lock()
            .map_err(|_| err("database mutex poisoned; reopen the store"))
    }

    fn moves(&self, sql: &str, args: impl rusqlite::Params) -> Result<Vec<MoveRecord>> {
        let db = self.db()?;
        let mut stmt = db.prepare(sql).map_err(err)?;
        let rows = stmt
            .query_map(args, |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                    r.get::<_, Option<String>>(10)?,
                    r.get::<_, Option<String>>(11)?,
                ))
            })
            .map_err(err)?;
        rows.map(|row| {
            let (id, key, from, to, via, state, undone_by, at, reverses, set_id, label) =
                row.map_err(err)?;
            Ok(MoveRecord {
                set_id,
                label,
                id,
                key: MailKey(key),
                from,
                to,
                via,
                state: decode(state)?,
                undone_by,
                reverses,
                at,
            })
        })
        .collect()
    }
}

impl SqliteStore {
    fn finish_calendar_result(
        &self,
        change: &calendar::CalendarChange,
        reconcile: bool,
    ) -> Result<()> {
        if change.mutation.is_none() && !change.rejected {
            return Err(err("calendar result is still unresolved"));
        }
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        let (raw, finished): (String, bool) = tx
            .query_row(
                "SELECT body,finished FROM calendar_changes WHERE id=?",
                [change.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(err)?;
        let intent: calendar::CalendarChange = decode(raw)?;
        if finished
            && !(reconcile
                && !intent.rejected
                && matches!(
                    intent.mutation,
                    Some(
                        calendar::CalendarMutation::Unconfirmed { .. }
                            | calendar::CalendarMutation::Queued { .. }
                    )
                )
                && matches!(
                    change.mutation,
                    Some(calendar::CalendarMutation::Applied { .. })
                ))
        {
            return Err(err("calendar result was already recorded"));
        }
        if intent.matter_edit != change.matter_edit
            || intent.matter_origin != change.matter_origin
            || intent.transfer_matter != change.transfer_matter
            || intent.set_id != change.set_id
            || intent.calendar != change.calendar
            || intent.reverses != change.reverses
            || intent.before != change.before
            || intent.proposed != change.proposed
            || intent.operation != change.operation
        {
            return Err(err("calendar intent cannot be replaced"));
        }
        tx.execute(
            "UPDATE calendar_changes SET body=?,finished=1,reverses=? WHERE id=?",
            params![
                encode(change)?,
                if change.rejected {
                    None
                } else {
                    change.reverses
                },
                change.id
            ],
        )
        .map_err(err)?;
        if let (Some(original_id), Some(calendar::CalendarMutation::Applied { .. })) =
            (change.reverses, &change.mutation)
        {
            let raw = tx
                .query_row(
                    "SELECT body FROM calendar_changes WHERE id=?",
                    [original_id],
                    |r| r.get(0),
                )
                .map_err(err)?;
            let mut original: calendar::CalendarChange = decode(raw)?;
            if original.undone_by.is_some() {
                return Err(err("calendar change already undone"));
            }
            matter_store::withdraw(&tx, original_id)?;
            original.undone_by = Some(change.id);
            tx.execute(
                "UPDATE calendar_changes SET body=? WHERE id=?",
                params![encode(&original)?, original_id],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)?;
        Ok(())
    }

    fn applied_todo_updates(
        &self,
        revisions: &[calendar::TodoRevision],
    ) -> Result<Vec<calendar::CalendarChange>> {
        if revisions.is_empty() {
            return Ok(Vec::new());
        }
        let wanted: std::collections::HashSet<&calendar::TodoRevision> = revisions.iter().collect();
        let db = self.db()?;
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for chunk in revisions.chunks(200) {
            let mut uids: Vec<&str> = chunk.iter().map(|r| r.uid.as_str()).collect();
            uids.sort_unstable();
            uids.dedup();
            let mut revs: Vec<&str> = chunk.iter().map(|r| r.revision.as_str()).collect();
            revs.sort_unstable();
            revs.dedup();
            let sql = applied_todo_updates_sql(uids.len(), revs.len());
            let mut stmt = db.prepare(&sql).map_err(err)?;
            let params_iter = uids.into_iter().chain(revs);
            let rows = stmt
                .query_map(rusqlite::params_from_iter(params_iter), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .map_err(err)?;
            for row in rows {
                let (body, at) = row.map_err(err)?;
                let change = decode_calendar_row(body, at)?;
                if !seen.insert(change.id) {
                    continue;
                }
                let matches = matches!(
                    &change.mutation,
                    Some(calendar::CalendarMutation::Applied {
                        event: Some(after),
                        ..
                    }) if after.revision.as_ref().is_some_and(|rev| {
                        wanted.contains(&calendar::TodoRevision {
                            uid: after.uid.clone(),
                            calendar: after.calendar.clone(),
                            id: after.id.clone(),
                            revision: rev.clone(),
                        })
                    })
                );
                if matches {
                    out.push(change);
                }
            }
        }
        out.sort_by_key(|c| c.id);
        Ok(out)
    }
}

fn insert_outbox_row(tx: &rusqlite::Transaction<'_>, r: &OutboxRecord) -> Result<()> {
    // A closed set (an undo walk has read it to undo it) accepts no new confirmable
    // item. The check shares this insert's immediate transaction, so it cannot
    // interleave with a walk writing the marker: whichever commits first decides —
    // a row inserted before the marker is in the walk's snapshot (read after the
    // marker) and gets discarded; a row inserted after the marker is refused here.
    if matches!(r.state, OutboxState::Pending | OutboxState::Saving)
        && is_closed(tx, Some(&r.set_id))?
    {
        return Err(err(format!(
            "an undo of change set {} has run; prepare new items in a new set",
            r.set_id
        )));
    }
    tx.execute(
        "INSERT INTO outbox VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            r.id,
            r.set_id,
            r.subject,
            r.kind.as_str(),
            r.state.as_str(),
            r.payload,
            r.backend_id,
            r.token_hash,
            r.expires,
            r.result,
            r.at,
            next_seq(tx)?
        ],
    )
    .map_err(err)?;
    Ok(())
}

const SINGLE_SET_CHANGES_SQL: &str = "SELECT kind, at, body FROM (
  SELECT 'move' AS kind, at, seq, json_object('id',id,'set_id',set_id,'label',label,'key',key,'from',source,'to',destination,'via',via,'state',json(state),'undone_by',undone_by,'reverses',reverses,'at',at) AS body
  FROM moves WHERE set_id=?1
  UNION ALL
  SELECT 'calendar' AS kind, at, seq, body
  FROM calendar_changes WHERE set_id=?1
  UNION ALL
  SELECT 'outbox' AS kind, at, seq, json_object('id',id,'set_id',set_id,'subject',subject,'kind',kind,'state',state,'payload',payload,'backend_id',backend_id,'token_hash',NULL,'expires',expires,'result',result,'at',at) AS body
  FROM outbox WHERE set_id=?1 AND subject=?2
) ORDER BY seq DESC";

const RECENT_MOVE_SETS_SQL: &str = "SELECT seq, set_id FROM moves ORDER BY seq DESC";

const RECENT_CALENDAR_SETS_SQL: &str =
    "SELECT seq, set_id FROM calendar_changes WHERE set_id IS NOT NULL ORDER BY seq DESC";

const RECENT_OUTBOX_SETS_SQL: &str =
    "SELECT seq, set_id FROM outbox WHERE subject = ?1 ORDER BY seq DESC";

const UNSCOPED_PENDING_OUTBOX_SQL: &str = "SELECT o.id, o.set_id, o.at, o.seq,
  json_object('id',o.id,'set_id',o.set_id,'subject',o.subject,'kind',o.kind,'state',o.state,'payload',o.payload,'backend_id',o.backend_id,'token_hash',NULL,'expires',o.expires,'result',o.result,'at',o.at) AS body
FROM outbox o
WHERE o.subject = ?1
  AND o.state = 'pending'
  AND o.expires > unixepoch()
  AND NOT EXISTS (SELECT 1 FROM closed_sets c WHERE c.set_id = o.set_id)
ORDER BY o.at DESC, o.id DESC
LIMIT 20";

const RECENT_SET_META_SQL: &str = "SELECT
  (SELECT MAX(v) FROM (
    SELECT MAX(at) AS v FROM moves WHERE set_id = ?1
    UNION ALL
    SELECT MAX(COALESCE(json_extract(body, '$.at'), at)) AS v FROM calendar_changes WHERE set_id = ?1
    UNION ALL
    SELECT MAX(at) AS v FROM outbox WHERE set_id = ?1 AND subject = ?2
  )),
  EXISTS(SELECT 1 FROM closed_sets WHERE set_id = ?1)";

const RECENT_SET_MOVES_SQL: &str = "SELECT id, key, destination, state, reverses, label
FROM moves
WHERE set_id = ?1
ORDER BY id ASC";

const RECENT_SET_CALENDAR_SQL: &str = "SELECT
  id,
  COALESCE(json_extract(body, '$.operation'), ''),
  COALESCE(
    CASE WHEN json_extract(body, '$.proposed') IS NOT NULL
         THEN json_extract(body, '$.proposed.event.title')
         ELSE json_extract(body, '$.before.event.title')
    END,
    CASE WHEN json_extract(body, '$.mutation.state') = 'applied'
         THEN json_extract(body, '$.mutation.event.title')
    END,
    ''
  ),
  COALESCE(
    CASE WHEN json_extract(body, '$.proposed') IS NOT NULL
         THEN json_extract(body, '$.proposed.event.component')
         ELSE json_extract(body, '$.before.event.component')
    END = 'todo',
    0
  ),
  COALESCE(json_extract(body, '$.rejected'), 0) != 0,
  COALESCE(json_extract(body, '$.mutation.state') = 'applied', 0),
  COALESCE(json_extract(body, '$.matter_edit'), 0) != 0,
  json_extract(body, '$.undo.Matter.steps')
FROM calendar_changes
WHERE set_id = ?1
ORDER BY id DESC";

// `ORDER BY +seq DESC` intentionally prevents SQLite from choosing `outbox_subject_seq` over `outbox_set`.
const RECENT_SET_LATEST_OUTBOX_SQL: &str = "SELECT kind, state, expires, payload
FROM outbox
WHERE set_id = ?1 AND subject = ?2
ORDER BY +seq DESC
LIMIT 1";

const PENDING_OUTBOX_SET_SQL: &str = "SELECT o.id, o.set_id, o.expires
FROM outbox o
WHERE o.set_id=?1 AND o.subject=?2 AND o.state='pending' AND o.expires>?3
  AND NOT EXISTS (SELECT 1 FROM closed_sets c WHERE c.set_id=o.set_id)
ORDER BY o.seq ASC";

const PENDING_OUTBOX_ALL_SQL: &str = "SELECT o.id, o.set_id, o.expires
FROM outbox o
WHERE o.subject=?1 AND o.state='pending' AND o.expires>?2
  AND NOT EXISTS (SELECT 1 FROM closed_sets c WHERE c.set_id=o.set_id)
ORDER BY o.seq ASC";

const OPEN_INTENTS_SQL: &str = r#"SELECT * FROM moves WHERE state = '"intent"' ORDER BY id"#;

const SET_MOVE_STATUS_SQL: &str = "SELECT
  EXISTS(SELECT 1 FROM moves WHERE set_id=?1 AND state=?2),
  EXISTS(SELECT 1 FROM moves WHERE set_id=?1 AND state=?3)";

const PENDING_CALENDAR_CHANGES_SQL: &str = "SELECT body, at FROM calendar_changes
WHERE (finished = 0 OR json_extract(body, '$.mutation.state') IS NOT 'applied')
  AND COALESCE(json_extract(body, '$.rejected'), 0) = 0
ORDER BY id";

const CALENDAR_CHANGES_IN_SET_AFTER_SQL: &str = "SELECT body, at FROM calendar_changes
WHERE set_id = ?1 AND id > ?2 AND reverses IS NULL AND json_extract(body, '$.reverses') IS NULL
ORDER BY id";

const LATEST_CALENDAR_CREATE_SQL: &str = "SELECT body, at FROM calendar_changes
WHERE json_extract(body, '$.operation') = 'create'
  AND COALESCE(json_extract(body, '$.rejected'), 0) = 0
  AND json_extract(body, '$.calendar') = ?1
  AND json_extract(body, '$.proposed.event.uid') = ?2
ORDER BY id DESC
LIMIT 1";

const TRANSFER_CALENDAR_CHANGES_SQL: &str = "SELECT body, at FROM calendar_changes
WHERE json_extract(body, '$.transfer_matter') IS NOT NULL
  AND COALESCE(json_extract(body, '$.rejected'), 0) = 0
ORDER BY id";

const CALENDAR_REVERSES_EXISTS_SQL: &str =
    "SELECT EXISTS(SELECT 1 FROM calendar_changes WHERE reverses=?)";

const MATTER_HISTORY_EMPTY_SQL: &str = "SELECT body, at
FROM calendar_changes
WHERE id IN (
    SELECT id FROM calendar_changes
    WHERE (finished = 0 OR json_extract(body, '$.mutation.state') IS NOT 'applied')
      AND COALESCE(json_extract(body, '$.rejected'), 0) = 0
    UNION
    SELECT id FROM calendar_changes
    WHERE json_extract(body, '$.transfer_matter') IS NOT NULL
      AND COALESCE(json_extract(body, '$.rejected'), 0) = 0
    UNION
    SELECT id FROM calendar_changes
    WHERE json_extract(body, '$.operation') = 'create'
      AND json_extract(body, '$.proposed.event.component') = 'todo'
      AND COALESCE(json_extract(body, '$.rejected'), 0) = 0
)
ORDER BY id";

fn applied_todo_updates_sql(uid_count: usize, rev_count: usize) -> String {
    format!(
        "SELECT body, at FROM calendar_changes \
         WHERE json_extract(body, '$.operation') = 'update' \
           AND COALESCE(json_extract(body, '$.rejected'), 0) = 0 \
           AND json_extract(body, '$.undone_by') IS NULL \
           AND json_extract(body, '$.mutation.state') = 'applied' \
           AND json_extract(body, '$.mutation.event.component') = 'todo' \
           AND json_extract(body, '$.mutation.event.uid') IN ({}) \
           AND json_extract(body, '$.mutation.event.revision') IN ({}) \
         ORDER BY id",
        placeholders(uid_count),
        placeholders(rev_count)
    )
}

fn matter_history_with_revisions_sql(uid_count: usize, rev_count: usize) -> String {
    format!(
        "SELECT body, at \
         FROM calendar_changes \
         WHERE id IN ( \
             SELECT id FROM calendar_changes \
             WHERE (finished = 0 OR json_extract(body, '$.mutation.state') IS NOT 'applied') \
               AND COALESCE(json_extract(body, '$.rejected'), 0) = 0 \
             UNION \
             SELECT id FROM calendar_changes \
             WHERE json_extract(body, '$.transfer_matter') IS NOT NULL \
               AND COALESCE(json_extract(body, '$.rejected'), 0) = 0 \
             UNION \
             SELECT id FROM calendar_changes \
             WHERE json_extract(body, '$.operation') = 'create' \
               AND json_extract(body, '$.proposed.event.component') = 'todo' \
               AND COALESCE(json_extract(body, '$.rejected'), 0) = 0 \
             UNION \
             SELECT id FROM calendar_changes \
             WHERE json_extract(body, '$.operation') = 'update' \
               AND COALESCE(json_extract(body, '$.rejected'), 0) = 0 \
               AND json_extract(body, '$.undone_by') IS NULL \
               AND json_extract(body, '$.mutation.state') = 'applied' \
               AND json_extract(body, '$.mutation.event.component') = 'todo' \
               AND json_extract(body, '$.mutation.event.uid') IN ({}) \
               AND json_extract(body, '$.mutation.event.revision') IN ({}) \
         ) \
         ORDER BY id",
        placeholders(uid_count),
        placeholders(rev_count)
    )
}

fn decode_calendar_row(body: String, at: i64) -> Result<calendar::CalendarChange> {
    decode::<calendar::CalendarChange>(body).map(|mut c| {
        if c.at.is_none() {
            c.at = Some(at);
        }
        c
    })
}

fn placeholders(count: usize) -> String {
    let mut s = String::with_capacity(count.saturating_mul(2));
    for i in 0..count {
        if i > 0 {
            s.push(',');
        }
        s.push('?');
    }
    s
}

fn verdicts_sql(count: usize) -> String {
    format!(
        "SELECT key, body FROM verdicts \
         WHERE id IN (SELECT MAX(id) FROM verdicts WHERE key IN ({}) GROUP BY key)",
        placeholders(count)
    )
}

fn hands_off_keys_sql(count: usize) -> String {
    format!(
        "SELECT key FROM hands_off WHERE key IN ({})",
        placeholders(count)
    )
}

struct SeqCursor<'stmt> {
    rows: rusqlite::Rows<'stmt>,
    head: Option<(i64, String)>,
}

impl<'stmt> SeqCursor<'stmt> {
    fn new(mut rows: rusqlite::Rows<'stmt>) -> Result<Self> {
        let head = Self::read_next(&mut rows)?;
        Ok(Self { rows, head })
    }

    fn read_next(rows: &mut rusqlite::Rows<'stmt>) -> Result<Option<(i64, String)>> {
        match rows.next().map_err(err)? {
            Some(row) => Ok(Some((
                row.get::<_, i64>(0).map_err(err)?,
                row.get::<_, String>(1).map_err(err)?,
            ))),
            None => Ok(None),
        }
    }

    fn peek_seq(&self) -> Option<i64> {
        self.head.as_ref().map(|(seq, _)| *seq)
    }

    fn take_while_seq(&mut self, target_seq: i64, out: &mut Vec<String>) -> Result<()> {
        while let Some((seq, _)) = self.head {
            if seq != target_seq {
                break;
            }
            let (_, set_id) = self.head.take().expect("head checked above");
            out.push(set_id);
            self.head = Self::read_next(&mut self.rows)?;
        }
        Ok(())
    }
}

/// 3-way merge over the covering sequence indexes to collect up to `limit` distinct `set_id`
/// values ordered by `MAX(seq) DESC, set_id DESC` without scanning full history.
fn recent_set_ids(conn: &Connection, subject: &str, limit: usize) -> Result<Vec<String>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut move_stmt = conn.prepare(RECENT_MOVE_SETS_SQL).map_err(err)?;
    let mut cal_stmt = conn.prepare(RECENT_CALENDAR_SETS_SQL).map_err(err)?;
    let mut outbox_stmt = conn.prepare(RECENT_OUTBOX_SETS_SQL).map_err(err)?;

    let mut c_moves = SeqCursor::new(move_stmt.query([]).map_err(err)?)?;
    let mut c_cal = SeqCursor::new(cal_stmt.query([]).map_err(err)?)?;
    let mut c_outbox = SeqCursor::new(outbox_stmt.query([subject]).map_err(err)?)?;

    let mut seen = std::collections::HashSet::with_capacity(limit);
    let mut recent = Vec::with_capacity(limit);
    let mut batch = Vec::new();

    while recent.len() < limit {
        let Some(max_seq) = [c_moves.peek_seq(), c_cal.peek_seq(), c_outbox.peek_seq()]
            .into_iter()
            .flatten()
            .max()
        else {
            break;
        };
        batch.clear();
        c_moves.take_while_seq(max_seq, &mut batch)?;
        c_cal.take_while_seq(max_seq, &mut batch)?;
        c_outbox.take_while_seq(max_seq, &mut batch)?;
        if batch.len() > 1 {
            batch.sort_unstable_by(|a, b| b.cmp(a));
        }
        for set_id in batch.drain(..) {
            if seen.insert(set_id.clone()) {
                recent.push(set_id);
                if recent.len() == limit {
                    break;
                }
            }
        }
    }
    Ok(recent)
}

impl Store for SqliteStore {
    fn commit_matter_changes(
        &self,
        uid: &str,
        record: Option<&matter::Record>,
        change: &calendar::CalendarChange,
        settled: &[i64],
    ) -> Result<calendar::CalendarChange> {
        matter_store::commit(&mut *self.db()?, uid, record, change, settled)
    }
    fn matter_deliveries(&self) -> Result<Vec<matter::Delivery>> {
        matter_store::deliveries(&*self.db()?)
    }
    fn claim_matter_delivery(&self, id: &str, space: &str) -> Result<bool> {
        Ok(self.db()?.execute("UPDATE matter_deliveries SET space=?2 WHERE id=?1 AND finished=0 AND (space IS NULL OR space=?2)", params![id, space]).map_err(err)? == 1)
    }
    fn finish_matter_delivery(
        &self,
        delivery: &matter::Delivery,
        space: &str,
        pointer: &str,
    ) -> Result<()> {
        matter_store::finish_delivery(&mut *self.db()?, delivery, space, pointer)
    }
    fn publish_judgment(&self, verdict: &Verdict, input: Option<&Message>) -> Result<()> {
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        let input = input.filter(|_| matches!(verdict.body, VerdictBody::Judged { .. }));
        let key = &verdict.key.0;
        let body = encode(verdict)?;
        let message = input.map(encode).transpose()?;
        tx.execute("DELETE FROM deferred_matter_mails WHERE key=?", [key])
            .map_err(err)?;
        tx.execute(
            "INSERT INTO verdicts(key,body) VALUES(?,?)",
            params![key, body],
        )
        .map_err(err)?;
        if let Some(message) = message {
            tx.execute(
                "INSERT INTO deferred_matter_mails(key,message,verdict,set_id) VALUES(?,?,?,NULL)",
                params![key, message, body],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)
    }
    fn publish_judgment_wave(
        &self,
        items: &[JudgmentWaveItem<'_>],
    ) -> Result<Vec<stagecoach_types::WaveConflict>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let mut encoded = Vec::with_capacity(items.len());
        for item in items {
            let body = encode(item.verdict)?;
            let message = (!item.retry)
                .then_some(item.input)
                .flatten()
                .filter(|_| matches!(item.verdict.body, VerdictBody::Judged { .. }))
                .map(encode)
                .transpose()?;
            encoded.push((&item.verdict.key.0, body, message));
        }
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        let mut conflicts = Vec::new();
        let mut published_reviews: std::collections::HashMap<&MailKey, &[EventReview]> =
            std::collections::HashMap::new();
        {
            let mut select_verdict = tx
                .prepare("SELECT body FROM verdicts WHERE key=? ORDER BY id DESC LIMIT 1")
                .map_err(err)?;
            let mut delete_deferred = tx
                .prepare("DELETE FROM deferred_matter_mails WHERE key=?")
                .map_err(err)?;
            let mut insert_verdict = tx
                .prepare("INSERT INTO verdicts(key,body) VALUES(?,?)")
                .map_err(err)?;
            let mut insert_deferred = tx
                .prepare(
                    "INSERT INTO deferred_matter_mails(key,message,verdict,set_id) VALUES(?,?,?,NULL)",
                )
                .map_err(err)?;

            for (index, (item, (key, body, message))) in items.iter().zip(&encoded).enumerate() {
                let current: Option<Verdict> = select_verdict
                    .query_row([key.as_str()], |r| r.get::<_, String>(0))
                    .optional()
                    .map_err(err)?
                    .map(decode)
                    .transpose()?;
                if current.as_ref() != item.expected_verdict {
                    conflicts.push(stagecoach_types::WaveConflict {
                        index,
                        winner: current,
                    });
                    continue;
                }
                if item.retry {
                    insert_verdict
                        .execute(params![key.as_str(), body.as_str()])
                        .map_err(err)?;
                } else {
                    delete_deferred.execute([key.as_str()]).map_err(err)?;
                    insert_verdict
                        .execute(params![key.as_str(), body.as_str()])
                        .map_err(err)?;
                    if let Some(message) = message {
                        insert_deferred
                            .execute(params![key.as_str(), message.as_str(), body.as_str()])
                            .map_err(err)?;
                    }
                    published_reviews.insert(&item.verdict.key, item.reviews);
                }
            }
        }
        if !published_reviews.is_empty() {
            let mut reviews: Vec<EventReview> = tx
                .query_row(
                    "SELECT value FROM settings WHERE key=?",
                    [EVENT_REVIEWS],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(err)?
                .map(decode)
                .transpose()?
                .unwrap_or_default();
            let before = reviews.len();
            reviews.retain(|r| !published_reviews.contains_key(&r.key));
            let mut added = false;
            for item_reviews in published_reviews.values() {
                if !item_reviews.is_empty() {
                    added = true;
                    reviews.extend(item_reviews.iter().cloned());
                }
            }
            if reviews.len() != before || added {
                reviews.sort_by_key(|r| (r.recorded_at, r.key.clone(), r.event_index));
                tx.execute(
                    "INSERT INTO settings(key,value) VALUES (?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                    params![EVENT_REVIEWS, encode(&reviews)?],
                )
                .map_err(err)?;
            }
        }
        if conflicts.len() < items.len() {
            tx.commit().map_err(err)?;
        }
        Ok(conflicts)
    }
    fn sent_header(&self, key: &MailKey) -> Result<Option<Message>> {
        sent_headers::get(self, key)
    }
    fn cache_sent_header(&self, header: &Message) -> Result<()> {
        sent_headers::put(self, header)
    }
    fn cache_sent_headers(&self, headers: &[Message]) -> Result<()> {
        sent_headers::put_batch(self, headers)
    }
    fn has_sent_receipt(&self, uid: &str, key: &MailKey) -> Result<bool> {
        matter_store::has_sent_receipt(self, uid, key)
    }
    fn matter_inputs(&self) -> Result<Vec<MatterInput>> {
        let db = self.db()?;
        let query = "SELECT message,verdict FROM deferred_matter_mails ORDER BY id";
        let mut stmt = db.prepare(query).map_err(err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(err)?;
        rows.map(|r| {
            let (m, v) = r.map_err(err)?;
            Ok((decode(m)?, decode(v)?))
        })
        .collect()
    }
    fn pending_matter_inputs(&self) -> Result<MatterInputs<'_>> {
        let db = self.db()?;
        let mut statement = db
            .prepare("SELECT id FROM deferred_matter_mails ORDER BY id")
            .map_err(err)?;
        let ids = statement
            .query_map([], |r| r.get::<_, i64>(0))
            .map_err(err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(err)?;
        Ok(Box::new(ids.into_iter().map(|id| {
            let db = self.db()?;
            let (message, verdict): (String, String) = db
                .query_row(
                    "SELECT message, verdict FROM deferred_matter_mails WHERE id=?",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(err)?;
            Ok((decode(message)?, decode(verdict)?))
        })))
    }
    fn finish_matter_mail(&self, key: &MailKey) -> Result<()> {
        self.db()?
            .execute("DELETE FROM deferred_matter_mails WHERE key=?", [&key.0])
            .map_err(err)?;
        Ok(())
    }
    fn matters(&self) -> Result<Vec<matter::Record>> {
        let mut db = self.db()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)
            .map_err(err)?;
        let records = matter_store::read(&tx)?;
        tx.commit().map_err(err)?;
        Ok(records)
    }
    fn matter(&self, uid: &str) -> Result<Option<matter::Record>> {
        let mut db = self.db()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)
            .map_err(err)?;
        let record = matter_store::read_one(&tx, uid)?;
        tx.commit().map_err(err)?;
        Ok(record)
    }
    fn matter_census(&self) -> Result<matter::MatterCensus> {
        matter_store::census(&mut *self.db()?)
    }
    fn matter_calendars(&self) -> Result<std::collections::BTreeSet<String>> {
        matter_store::list_scope(&*self.db()?)
    }
    fn matters_for_todo(&self, todo_uid: &str) -> Result<Vec<matter::Record>> {
        let records = matter_store::matters_for_todo(&mut *self.db()?, todo_uid)?;
        // The SQL narrows; the record's own binding decides.
        Ok(records
            .into_iter()
            .filter(|r| r.todo_uid() == todo_uid)
            .collect())
    }
    fn matter_for_mail(&self, key: &MailKey) -> Result<Option<String>> {
        matter_store::matter_for_mail(&*self.db()?, key)
    }
    fn matters_with_keys(
        &self,
        keys: &[matter::MatterKey],
    ) -> Result<Vec<(String, matter::State)>> {
        matter_store::matters_with_keys(&*self.db()?, keys)
    }
    fn has_verified_todo_create(&self, uids: &[String]) -> Result<bool> {
        matter_store::has_verified_todo_create(&*self.db()?, uids)
    }
    fn publish_matter_census(
        &self,
        records: &[matter::Record],
        calendars: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        matter_store::publish_census(&mut *self.db()?, records, calendars)
    }
    fn changes(&self, set_id: Option<&str>, subject: &str) -> Result<Vec<ChangeRecord>> {
        let mut db = self.db()?;
        let decode_row = |row: rusqlite::Result<(String, i64, String)>| {
            let (kind, at, body) = row.map_err(err)?;
            match kind.as_str() {
                "move" => decode(body).map(ChangeRecord::Move),
                "calendar" => decode_calendar_row(body, at).map(ChangeRecord::Calendar),
                _ => decode(body).map(ChangeRecord::Outbox),
            }
        };
        if let Some(set_id) = set_id {
            let mut stmt = db.prepare(SINGLE_SET_CHANGES_SQL).map_err(err)?;
            let rows = stmt
                .query_map(params![set_id, subject], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(err)?;
            return rows.map(decode_row).collect();
        }
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)
            .map_err(err)?;
        let recent = recent_set_ids(&tx, subject, 20)?;
        if recent.is_empty() {
            tx.commit().map_err(err)?;
            return Ok(Vec::new());
        }
        let in_clause = placeholders(recent.len());
        let mut raw_rows: Vec<(i64, String, &'static str, i64, String)> = Vec::new();
        {
            let sql = format!(
                "SELECT set_id, at, seq, json_object('id',id,'set_id',set_id,'label',label,'key',key,'from',source,'to',destination,'via',via,'state',json(state),'undone_by',undone_by,'reverses',reverses,'at',at) \
                 FROM moves WHERE set_id IN ({in_clause})"
            );
            let mut stmt = tx.prepare(&sql).map_err(err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(recent.iter()), |r| {
                    Ok((
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(0)?,
                        "move",
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .map_err(err)?;
            for row in rows {
                raw_rows.push(row.map_err(err)?);
            }
        }
        {
            let sql = format!(
                "SELECT set_id, at, seq, body FROM calendar_changes WHERE set_id IN ({in_clause})"
            );
            let mut stmt = tx.prepare(&sql).map_err(err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(recent.iter()), |r| {
                    Ok((
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(0)?,
                        "calendar",
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .map_err(err)?;
            for row in rows {
                raw_rows.push(row.map_err(err)?);
            }
        }
        let mut seen_outbox_ids = std::collections::HashSet::new();
        {
            let sql = format!(
                "SELECT id, set_id, at, seq, json_object('id',id,'set_id',set_id,'subject',subject,'kind',kind,'state',state,'payload',payload,'backend_id',backend_id,'token_hash',NULL,'expires',expires,'result',result,'at',at) \
                 FROM outbox WHERE set_id IN ({in_clause}) AND subject = ?"
            );
            let mut stmt = tx.prepare(&sql).map_err(err)?;
            let params_iter = recent
                .iter()
                .map(String::as_str)
                .chain(std::iter::once(subject));
            let rows = stmt
                .query_map(rusqlite::params_from_iter(params_iter), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(4)?,
                    ))
                })
                .map_err(err)?;
            for row in rows {
                let (id, seq, set_id, at, body) = row.map_err(err)?;
                seen_outbox_ids.insert(id);
                raw_rows.push((seq, set_id, "outbox", at, body));
            }
        }
        {
            let mut stmt = tx.prepare(UNSCOPED_PENDING_OUTBOX_SQL).map_err(err)?;
            let rows = stmt
                .query_map(params![subject], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                })
                .map_err(err)?;
            for row in rows {
                let (id, set_id, at, seq, body) = row.map_err(err)?;
                if seen_outbox_ids.insert(id) {
                    raw_rows.push((seq, set_id, "outbox", at, body));
                }
            }
        }
        tx.commit().map_err(err)?;
        raw_rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        raw_rows
            .into_iter()
            .map(|(_, _, kind, at, body)| match kind {
                "move" => decode(body).map(ChangeRecord::Move),
                "calendar" => decode_calendar_row(body, at).map(ChangeRecord::Calendar),
                _ => decode(body).map(ChangeRecord::Outbox),
            })
            .collect()
    }
    fn recent_set_summaries(&self, subject: &str) -> Result<Vec<RecentSetSummary>> {
        let mut db = self.db()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)
            .map_err(err)?;
        let recent = recent_set_ids(&tx, subject, 20)?;
        if recent.is_empty() {
            tx.commit().map_err(err)?;
            return Ok(Vec::new());
        }
        let mut meta_stmt = tx.prepare(RECENT_SET_META_SQL).map_err(err)?;
        let mut moves_stmt = tx.prepare(RECENT_SET_MOVES_SQL).map_err(err)?;
        let mut cal_stmt = tx.prepare(RECENT_SET_CALENDAR_SQL).map_err(err)?;
        let mut outbox_stmt = tx.prepare(RECENT_SET_LATEST_OUTBOX_SQL).map_err(err)?;

        let mut summaries = Vec::with_capacity(recent.len());
        for set_id in recent {
            let (at, is_closed): (Option<i64>, bool) = meta_stmt
                .query_row(params![&set_id, subject], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(err)?;

            let move_rows = moves_stmt
                .query_map(params![&set_id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ))
                })
                .map_err(err)?;
            let mut moves = Vec::new();
            for row in move_rows {
                let (id, key, to, state_json, reverses, label) = row.map_err(err)?;
                moves.push(MoveLabelRow {
                    id,
                    key: MailKey(key),
                    to,
                    state: decode(state_json)?,
                    reverses,
                    label,
                });
            }
            if !moves.is_empty() {
                summaries.push(RecentSetSummary {
                    set_id,
                    at,
                    is_closed,
                    label_data: RecentSetLabelData::Moves(moves),
                });
                continue;
            }

            let cal_rows = cal_stmt
                .query_map(params![&set_id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, bool>(3)?,
                        r.get::<_, bool>(4)?,
                        r.get::<_, bool>(5)?,
                        r.get::<_, bool>(6)?,
                        r.get::<_, Option<String>>(7)?,
                    ))
                })
                .map_err(err)?;
            let mut raw_cal = Vec::new();
            let mut claimed = std::collections::HashSet::new();
            for row in cal_rows {
                let (id, operation, title, is_todo, rejected, is_applied, matter_edit, steps_json) =
                    row.map_err(err)?;
                if let Some(steps_json) = steps_json {
                    let steps: Vec<i64> = decode(steps_json)?;
                    claimed.extend(steps);
                }
                raw_cal.push((
                    id,
                    matter_edit,
                    CalendarLabelRow {
                        operation,
                        title,
                        is_todo,
                        rejected,
                        is_applied,
                    },
                ));
            }
            let visible_cal: Vec<CalendarLabelRow> = raw_cal
                .into_iter()
                .filter(|(id, matter_edit, row)| {
                    !(*matter_edit && claimed.contains(id) && !row.rejected && row.is_applied)
                })
                .map(|(_, _, row)| row)
                .collect();
            if !visible_cal.is_empty() {
                summaries.push(RecentSetSummary {
                    set_id,
                    at,
                    is_closed,
                    label_data: RecentSetLabelData::Calendar(visible_cal),
                });
                continue;
            }

            let latest_outbox = outbox_stmt
                .query_row(params![&set_id, subject], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .optional()
                .map_err(err)?;
            let label_data = match latest_outbox {
                Some((kind_str, state_str, expires, payload)) => {
                    let kind = OutboxKind::parse(&kind_str)
                        .ok_or_else(|| err(format!("unknown outbox kind {kind_str}")))?;
                    let state = OutboxState::parse(&state_str)
                        .ok_or_else(|| err(format!("unknown outbox state {state_str}")))?;
                    RecentSetLabelData::Outbox(OutboxLabelRow {
                        kind,
                        state,
                        expires,
                        payload,
                    })
                }
                None => RecentSetLabelData::Empty,
            };
            summaries.push(RecentSetSummary {
                set_id,
                at,
                is_closed,
                label_data,
            });
        }
        drop(meta_stmt);
        drop(moves_stmt);
        drop(cal_stmt);
        drop(outbox_stmt);
        tx.commit().map_err(err)?;
        Ok(summaries)
    }
    fn pending_outbox(
        &self,
        set_id: Option<&str>,
        subject: &str,
        now: i64,
    ) -> Result<Vec<PendingOutbox>> {
        let db = self.db()?;
        let map_row = |r: &rusqlite::Row<'_>| {
            Ok(PendingOutbox {
                id: r.get(0)?,
                set_id: r.get(1)?,
                expires: r.get(2)?,
            })
        };
        if let Some(set_id) = set_id {
            let mut stmt = db.prepare(PENDING_OUTBOX_SET_SQL).map_err(err)?;
            let rows = stmt
                .query_map(params![set_id, subject, now], map_row)
                .map_err(err)?;
            return rows.map(|r| r.map_err(err)).collect();
        }
        let mut stmt = db.prepare(PENDING_OUTBOX_ALL_SQL).map_err(err)?;
        let rows = stmt
            .query_map(params![subject, now], map_row)
            .map_err(err)?;
        rows.map(|r| r.map_err(err)).collect()
    }
    fn set_move_status(&self, set_id: &str) -> Result<SetMoveStatus> {
        let db = self.db()?;
        let (has_intent_move, has_unverified_move): (bool, bool) = db
            .query_row(
                SET_MOVE_STATUS_SQL,
                params![
                    set_id,
                    encode(&MoveState::Intent)?,
                    encode(&MoveState::Unverified)?
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(err)?;
        Ok(SetMoveStatus {
            has_intent_move,
            has_unverified_move,
        })
    }
    fn close_set(&self, set: &str, subject: &str, at: i64) -> Result<()> {
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        let foreign: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM outbox WHERE set_id=?1 AND subject<>?2)",
                params![set, subject],
                |r| r.get(0),
            )
            .map_err(err)?;
        if foreign {
            return Err(err(
                "cannot undo a set containing another owner's outbox items; use the identity that created them",
            ));
        }
        if !is_closed(&tx, Some(set))? {
            tx.execute(
                "INSERT INTO closed_sets(set_id,actor,closed_at) VALUES(?,?,?)",
                params![set, subject, at],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)
    }
    fn set_is_closed(&self, set: &str) -> Result<bool> {
        is_closed(&*self.db()?, Some(set))
    }
    fn insert_outbox(&self, r: &OutboxRecord) -> Result<()> {
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        insert_outbox_row(&tx, r)?;
        tx.commit().map_err(err)?;
        Ok(())
    }
    fn replace_pending_mail(
        &self,
        original: &str,
        token_hash: &[u8],
        now: i64,
        replacement: &OutboxRecord,
    ) -> Result<()> {
        if replacement.kind != stagecoach_types::OutboxKind::Send
            || replacement.state != OutboxState::Pending
        {
            return Err(err("a mail edit requires a pending send"));
        }
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        insert_outbox_row(&tx, replacement)?;
        let matched = tx
            .execute(
                "UPDATE outbox SET state='discarded', token_hash=NULL
             WHERE id=?1 AND kind='send' AND state='pending' AND token_hash=?2
               AND expires>?3 AND subject=?4 AND set_id=?5 AND id<>?6",
                params![
                    original,
                    token_hash,
                    now,
                    replacement.subject,
                    replacement.set_id,
                    replacement.id
                ],
            )
            .map_err(err)?;
        if matched != 1 {
            return Err(err("confirmation changed or expired; refresh the item"));
        }
        tx.commit().map_err(err)
    }
    fn outbox(&self, id: &str) -> Result<Option<OutboxRecord>> {
        self.db()?
            .query_row("SELECT * FROM outbox WHERE id=?", [id], outbox_row)
            .optional()
            .map_err(err)
    }
    fn list_outbox(&self, set_id: Option<&str>, subject: &str) -> Result<Vec<OutboxRecord>> {
        let db = self.db()?;
        let mut stmt = db.prepare("SELECT * FROM outbox WHERE (?1 IS NULL OR set_id=?1) AND subject=?2 ORDER BY at,id").map_err(err)?;
        let rows = stmt
            .query_map(params![set_id, subject], outbox_row)
            .map_err(err)?;
        rows.map(|r| r.map_err(err)).collect()
    }
    fn claim_outbox(
        &self,
        id: &str,
        subject: &str,
        token_hash: &[u8],
        now: i64,
        state: stagecoach_types::OutboxState,
    ) -> Result<bool> {
        let (_, target) = outbox_transition(OutboxState::Pending, state)?;
        Ok(self
            .db()?
            .execute(
                "UPDATE outbox AS item SET state=?1,token_hash=NULL
            WHERE id=?2 AND subject=?3 AND token_hash=?4 AND expires>?5 AND state='pending'
            AND (?1<>'sending' OR NOT EXISTS (
                SELECT 1 FROM closed_sets closed WHERE closed.set_id=item.set_id
            ))",
                params![target.as_str(), id, subject, token_hash, now],
            )
            .map_err(err)?
            == 1)
    }
    fn finish_outbox(
        &self,
        id: &str,
        expected: stagecoach_types::OutboxState,
        state: stagecoach_types::OutboxState,
        backend_id: Option<&str>,
        result: Option<&str>,
    ) -> Result<()> {
        let (from, to) = outbox_transition(expected, state)?;
        let n = self.db()?.execute("UPDATE outbox SET state=?,backend_id=COALESCE(?,backend_id),result=COALESCE(?,result) WHERE id=? AND state=?",
            params![to.as_str(),backend_id,result,id,from.as_str()]).map_err(err)?;
        if n != 1 {
            return Err(err("outbox state changed; inspect changes before retrying"));
        }
        Ok(())
    }

    fn begin_calendar(&self, change: &calendar::CalendarChange) -> Result<i64> {
        if change.mutation.is_some()
            || change.rejected
            || change.undo.is_some()
            || change.undone_by.is_some()
        {
            return Err(err("new calendar intent must be unresolved"));
        }
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        if change.reverses.is_none() {
            require_open_set(&tx, change.set_id.as_deref())?;
        }
        if let Some(id) = change.reverses {
            let raw: String = tx
                .query_row("SELECT body FROM calendar_changes WHERE id=?", [id], |r| {
                    r.get(0)
                })
                .map_err(err)?;
            let original: calendar::CalendarChange = decode(raw)?;
            let reserved: bool = tx
                .query_row(CALENDAR_REVERSES_EXISTS_SQL, [id], |r| r.get(0))
                .map_err(err)?;
            if reserved
                || original.undo.is_none()
                || original.undone_by.is_some()
                || !matches!(
                    original.mutation,
                    Some(calendar::CalendarMutation::Applied { .. })
                )
            {
                return Err(err(
                    "calendar undo is unavailable or already reserved; inspect changes",
                ));
            }
        }
        tx.execute(
            "INSERT INTO calendar_changes(body,reverses,set_id,seq) VALUES (?,?,?,?)",
            params![
                encode(change)?,
                change.reverses,
                change.set_id,
                next_seq(&tx)?
            ],
        )
        .map_err(err)?;
        let id = tx.last_insert_rowid();
        let mut change = change.clone();
        change.id = id;
        tx.execute(
            "UPDATE calendar_changes SET body=? WHERE id=?",
            params![encode(&change)?, id],
        )
        .map_err(err)?;
        tx.commit().map_err(err)?;
        Ok(id)
    }
    fn finish_calendar(&self, change: &calendar::CalendarChange) -> Result<()> {
        self.finish_calendar_result(change, false)
    }
    fn confirm_matter_step(&self, change: &calendar::CalendarChange) -> Result<()> {
        self.finish_calendar_result(change, true)
    }
    fn calendar_change(&self, id: i64) -> Result<Option<calendar::CalendarChange>> {
        self.db()?
            .query_row(
                "SELECT body, at FROM calendar_changes WHERE id=?",
                [id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()
            .map_err(err)?
            .map(|(body, at)| decode_calendar_row(body, at))
            .transpose()
    }
    fn calendar_changes(&self) -> Result<Vec<calendar::CalendarChange>> {
        let db = self.db()?;
        let mut stmt = db
            .prepare("SELECT body, at FROM calendar_changes ORDER BY id")
            .map_err(err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(err)?;
        rows.map(|r| {
            let (body, at) = r.map_err(err)?;
            decode_calendar_row(body, at)
        })
        .collect()
    }
    fn pending_calendar_changes(&self) -> Result<Vec<calendar::CalendarChange>> {
        let db = self.db()?;
        let mut stmt = db.prepare(PENDING_CALENDAR_CHANGES_SQL).map_err(err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(err)?;
        rows.map(|r| {
            let (body, at) = r.map_err(err)?;
            decode_calendar_row(body, at)
        })
        .collect()
    }
    fn calendar_changes_in_set_after(
        &self,
        set_id: &str,
        after_id: i64,
    ) -> Result<Vec<calendar::CalendarChange>> {
        let db = self.db()?;
        let mut stmt = db.prepare(CALENDAR_CHANGES_IN_SET_AFTER_SQL).map_err(err)?;
        let rows = stmt
            .query_map(params![set_id, after_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })
            .map_err(err)?;
        rows.map(|r| {
            let (body, at) = r.map_err(err)?;
            decode_calendar_row(body, at)
        })
        .collect()
    }
    fn latest_calendar_create(
        &self,
        calendar: &str,
        uid: &str,
    ) -> Result<Option<calendar::CalendarChange>> {
        self.db()?
            .query_row(LATEST_CALENDAR_CREATE_SQL, params![calendar, uid], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })
            .optional()
            .map_err(err)?
            .map(|(body, at)| decode_calendar_row(body, at))
            .transpose()
    }
    fn calendar_changes_by_ids(&self, ids: &[i64]) -> Result<Vec<calendar::CalendarChange>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut unique: Vec<i64> = ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let db = self.db()?;
        let mut out = Vec::with_capacity(unique.len());
        for chunk in unique.chunks(500) {
            let sql = format!(
                "SELECT body, at FROM calendar_changes WHERE id IN ({}) ORDER BY id",
                placeholders(chunk.len())
            );
            let mut stmt = db.prepare(&sql).map_err(err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .map_err(err)?;
            for row in rows {
                let (body, at) = row.map_err(err)?;
                out.push(decode_calendar_row(body, at)?);
            }
        }
        Ok(out)
    }
    fn transfer_calendar_changes(&self) -> Result<Vec<calendar::CalendarChange>> {
        let db = self.db()?;
        let mut stmt = db.prepare(TRANSFER_CALENDAR_CHANGES_SQL).map_err(err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(err)?;
        rows.map(|r| {
            let (body, at) = r.map_err(err)?;
            decode_calendar_row(body, at)
        })
        .collect()
    }
    fn committed_matter_step_ids(
        &self,
        step_ids: &[i64],
    ) -> Result<std::collections::BTreeSet<i64>> {
        if step_ids.is_empty() {
            return Ok(std::collections::BTreeSet::new());
        }
        let mut unique: Vec<i64> = step_ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let db = self.db()?;
        let mut out = std::collections::BTreeSet::new();
        for chunk in unique.chunks(500) {
            let sql = format!(
                "SELECT DISTINCT je.value \
                 FROM calendar_changes c, json_each(c.body, '$.undo.Matter.steps') je \
                 WHERE json_extract(c.body, '$.undo.Matter.steps') IS NOT NULL \
                   AND je.value IN ({})",
                placeholders(chunk.len())
            );
            let mut stmt = db.prepare(&sql).map_err(err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                    r.get::<_, i64>(0)
                })
                .map_err(err)?;
            for row in rows {
                out.insert(row.map_err(err)?);
            }
        }
        Ok(out)
    }
    fn reversed_calendar_change_ids(&self, ids: &[i64]) -> Result<std::collections::BTreeSet<i64>> {
        if ids.is_empty() {
            return Ok(std::collections::BTreeSet::new());
        }
        let mut unique: Vec<i64> = ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let db = self.db()?;
        let mut out = std::collections::BTreeSet::new();
        for chunk in unique.chunks(500) {
            let sql = format!(
                "SELECT id FROM calendar_changes \
                 WHERE id IN ({}) AND json_extract(body, '$.undone_by') IS NOT NULL",
                placeholders(chunk.len())
            );
            let mut stmt = db.prepare(&sql).map_err(err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                    r.get::<_, i64>(0)
                })
                .map_err(err)?;
            for row in rows {
                out.insert(row.map_err(err)?);
            }
        }
        Ok(out)
    }
    fn matter_history_calendar_changes(
        &self,
        revisions: &[calendar::TodoRevision],
    ) -> Result<Vec<calendar::CalendarChange>> {
        let wanted: std::collections::HashSet<&calendar::TodoRevision> = revisions.iter().collect();
        let (first_chunk, rest) = if revisions.len() <= 200 {
            (revisions, &[][..])
        } else {
            revisions.split_at(200)
        };
        let db = self.db()?;
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        if first_chunk.is_empty() {
            let mut stmt = db.prepare(MATTER_HISTORY_EMPTY_SQL).map_err(err)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .map_err(err)?;
            for row in rows {
                let (body, at) = row.map_err(err)?;
                let change = decode_calendar_row(body, at)?;
                if seen.insert(change.id) {
                    out.push(change);
                }
            }
        } else {
            let mut uids: Vec<&str> = first_chunk.iter().map(|r| r.uid.as_str()).collect();
            uids.sort_unstable();
            uids.dedup();
            let mut revs: Vec<&str> = first_chunk.iter().map(|r| r.revision.as_str()).collect();
            revs.sort_unstable();
            revs.dedup();
            let sql = matter_history_with_revisions_sql(uids.len(), revs.len());
            let mut stmt = db.prepare(&sql).map_err(err)?;
            let params_iter = uids.into_iter().chain(revs);
            let rows = stmt
                .query_map(rusqlite::params_from_iter(params_iter), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .map_err(err)?;
            for row in rows {
                let (body, at) = row.map_err(err)?;
                let change = decode_calendar_row(body, at)?;
                if !seen.insert(change.id) {
                    continue;
                }
                let is_pending = !matches!(
                    change.mutation,
                    Some(calendar::CalendarMutation::Applied { .. })
                );
                let is_transfer = change.transfer_matter.is_some();
                let is_todo_create = change.operation == "create"
                    && change
                        .proposed
                        .as_ref()
                        .is_some_and(|p| p.event.component == calendar::Component::Todo);
                let is_matching_update = change.undone_by.is_none()
                    && change.operation == "update"
                    && matches!(
                        &change.mutation,
                        Some(calendar::CalendarMutation::Applied {
                            event: Some(after),
                            ..
                        }) if after.component == calendar::Component::Todo
                            && after.revision.as_ref().is_some_and(|rev| {
                                wanted.contains(&calendar::TodoRevision {
                                    uid: after.uid.clone(),
                                    calendar: after.calendar.clone(),
                                    id: after.id.clone(),
                                    revision: rev.clone(),
                                })
                            })
                    );
                if !change.rejected
                    && (is_pending || is_transfer || is_todo_create || is_matching_update)
                {
                    out.push(change);
                }
            }
        }
        drop(db);
        if !rest.is_empty() {
            for change in self.applied_todo_updates(rest)? {
                if seen.insert(change.id) {
                    out.push(change);
                }
            }
            out.sort_by_key(|c| c.id);
        }
        Ok(out)
    }
    fn get_setting(&self, key: &str) -> Result<Option<String>> {
        self.db()?
            .query_row("SELECT value FROM settings WHERE key=?", [key], |row| {
                row.get(0)
            })
            .optional()
            .map_err(err)
    }
    fn put_setting(&self, key: &str, value: &str) -> Result<()> {
        self.db()?.execute(
            "INSERT INTO settings(key,value) VALUES (?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        ).map_err(err)?;
        Ok(())
    }

    fn verdict(&self, key: &MailKey) -> Result<Option<Verdict>> {
        let raw = self
            .db()?
            .query_row(
                "SELECT body FROM verdicts WHERE key=? ORDER BY id DESC LIMIT 1",
                [&key.0],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(err)?;
        raw.map(decode).transpose()
    }
    fn verdicts(&self, keys: &[MailKey]) -> Result<std::collections::HashMap<MailKey, Verdict>> {
        if keys.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let mut unique: Vec<&str> = keys.iter().map(|k| k.0.as_str()).collect();
        unique.sort_unstable();
        unique.dedup();
        let db = self.db()?;
        let mut out = std::collections::HashMap::new();
        for chunk in unique.chunks(500) {
            let sql = verdicts_sql(chunk.len());
            let mut stmt = db.prepare(&sql).map_err(err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk.iter().copied()), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(err)?;
            for row in rows {
                let (key, raw) = row.map_err(err)?;
                out.insert(MailKey(key), decode(raw)?);
            }
        }
        Ok(out)
    }
    fn put_verdict(&self, v: &Verdict) -> Result<()> {
        self.db()?
            .execute(
                "INSERT INTO verdicts(key,body) VALUES (?,?)",
                params![v.key.0, encode(v)?],
            )
            .map_err(err)?;
        Ok(())
    }
    fn unjudgeable(&self) -> Result<Vec<Verdict>> {
        let db = self.db()?;
        let mut stmt = db.prepare("SELECT body FROM verdicts WHERE id IN (SELECT MAX(id) FROM verdicts GROUP BY key) ORDER BY id").map_err(err)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(err)?;
        let all: Vec<Verdict> = rows
            .map(|r| decode(r.map_err(err)?))
            .collect::<Result<_>>()?;
        Ok(all
            .into_iter()
            .filter(|v| matches!(v.body, VerdictBody::Unjudgeable { .. }))
            .collect())
    }
    fn begin_move(
        &self,
        intent: stagecoach_types::MoveIntent<'_>,
        reverses: Option<i64>,
    ) -> Result<i64> {
        Ok(self.begin_moves(&[(intent, reverses)])?[0])
    }
    fn begin_moves(&self, intents: &[(MoveIntent<'_>, Option<i64>)]) -> Result<Vec<i64>> {
        if intents.is_empty() {
            return Ok(Vec::new());
        }
        let intent_state = encode(&MoveState::Intent)?;
        let executed_state = encode(&MoveState::Executed)?;
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        let base_seq = next_seq_batch(&tx, intents.len())?;
        let mut ids = Vec::with_capacity(intents.len());
        {
            let mut check_closed = tx
                .prepare("SELECT EXISTS(SELECT 1 FROM closed_sets WHERE set_id=?)")
                .map_err(err)?;
            let mut check_reverse = tx
                .prepare(
                    "SELECT EXISTS(SELECT 1 FROM moves WHERE id=? AND key=? AND source=? AND destination=?
                     AND state=? AND undone_by IS NULL
                     AND NOT EXISTS(SELECT 1 FROM moves reverse WHERE reverse.reverses=moves.id AND reverse.state=?))",
                )
                .map_err(err)?;
            let mut insert_move = tx
                .prepare(
                    "INSERT INTO moves(key,source,destination,via,state,at,reverses,verdict_id,set_id,label,seq)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,(SELECT MAX(id) FROM verdicts WHERE key=?1),COALESCE(?8,'move-' || lower(hex(randomblob(16)))),?9,?10)",
                )
                .map_err(err)?;
            let mut insert_move_verdict = tx
                .prepare(
                    "INSERT INTO move_verdicts(move_id,body)
                     SELECT m.id,v.body FROM moves m JOIN verdicts v ON v.id=m.verdict_id WHERE m.id=?",
                )
                .map_err(err)?;

            for (idx, &(intent, reverses)) in intents.iter().enumerate() {
                let stagecoach_types::MoveIntent {
                    key,
                    from,
                    to,
                    via,
                    at,
                    set_id,
                    label,
                } = intent;
                if reverses.is_none() {
                    let closed: bool = check_closed
                        .query_row([set_id], |r| r.get(0))
                        .map_err(err)?;
                    if closed {
                        return Err(err("this change set was closed for undo"));
                    }
                }
                if let Some(original) = reverses {
                    let valid: bool = check_reverse
                        .query_row(
                            params![original, key.0, to, from, &executed_state, &intent_state],
                            |r| r.get(0),
                        )
                        .map_err(err)?;
                    if !valid {
                        return Err(err(format!(
                            "cannot reverse move {original}; inspect its state, folders and pending reversals"
                        )));
                    }
                }
                // Unscoped callers still get a durable singleton set in the same insert.
                // Capture publication order in the intent transaction; verdict timestamps may
                // predate their publication (run-start times and score-only retries).
                insert_move
                    .execute(params![
                        key.0,
                        from,
                        to,
                        via,
                        &intent_state,
                        at,
                        reverses,
                        set_id,
                        label,
                        base_seq + idx as i64
                    ])
                    .map_err(err)?;
                let id = tx.last_insert_rowid();
                if matches!(via, "cli" | "mcp") {
                    insert_move_verdict.execute([id]).map_err(err)?;
                }
                ids.push(id);
            }
        }
        tx.commit().map_err(err)?;
        Ok(ids)
    }
    fn record_rejected(&self, intent: stagecoach_types::MoveIntent<'_>) -> Result<i64> {
        Ok(self.record_rejected_batch(&[intent])?[0])
    }
    fn record_rejected_batch(&self, intents: &[MoveIntent<'_>]) -> Result<Vec<i64>> {
        if intents.is_empty() {
            return Ok(Vec::new());
        }
        let rejected_state = encode(&MoveState::Rejected)?;
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        let base_seq = next_seq_batch(&tx, intents.len())?;
        let mut ids = Vec::with_capacity(intents.len());
        {
            let mut check_closed = tx
                .prepare("SELECT EXISTS(SELECT 1 FROM closed_sets WHERE set_id=?)")
                .map_err(err)?;
            let mut insert_rejected = tx
                .prepare(
                    "INSERT INTO moves(key,source,destination,via,state,at,set_id,label,seq) VALUES (?,?,?,?,?,?,COALESCE(?,'move-' || lower(hex(randomblob(16)))),?,?)",
                )
                .map_err(err)?;

            for (idx, &intent) in intents.iter().enumerate() {
                let stagecoach_types::MoveIntent {
                    key,
                    from,
                    to,
                    via,
                    at,
                    set_id,
                    label,
                } = intent;
                let closed: bool = check_closed
                    .query_row([set_id], |r| r.get(0))
                    .map_err(err)?;
                if closed {
                    return Err(err("this change set was closed for undo"));
                }
                insert_rejected
                    .execute(params![
                        key.0,
                        from,
                        to,
                        via,
                        &rejected_state,
                        at,
                        set_id,
                        label,
                        base_seq + idx as i64
                    ])
                    .map_err(err)?;
                ids.push(tx.last_insert_rowid());
            }
        }
        tx.commit().map_err(err)?;
        Ok(ids)
    }
    fn finish_move(&self, id: i64, state: MoveState) -> Result<()> {
        self.finish_moves(&[(id, state)])
    }
    fn finish_moves(&self, finishes: &[(i64, MoveState)]) -> Result<()> {
        if finishes.is_empty() {
            return Ok(());
        }
        if finishes
            .iter()
            .any(|&(_, state)| state == MoveState::Intent)
        {
            return Err(err(
                "cannot finish a move as Intent; choose a terminal state",
            ));
        }
        let intent_state = encode(&MoveState::Intent)?;
        let executed_state = encode(&MoveState::Executed)?;
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        {
            let mut update_move = tx
                .prepare("UPDATE moves SET state=? WHERE id=? AND state=?")
                .map_err(err)?;
            let mut select_reverses = tx
                .prepare("SELECT reverses FROM moves WHERE id=?")
                .map_err(err)?;
            let mut update_undone = tx
                .prepare(
                    "UPDATE moves SET undone_by=? WHERE id=? AND undone_by IS NULL AND state=?",
                )
                .map_err(err)?;

            for &(id, state) in finishes {
                let count = update_move
                    .execute(params![encode(&state)?, id, &intent_state])
                    .map_err(err)?;
                if count != 1 {
                    return Err(err(format!(
                        "move {id} is missing or already finished; inspect the move log"
                    )));
                }
                let reverses: Option<i64> =
                    select_reverses.query_row([id], |r| r.get(0)).map_err(err)?;
                if let (MoveState::Executed, Some(original)) = (state, reverses) {
                    let count = update_undone
                        .execute(params![id, original, &executed_state])
                        .map_err(err)?;
                    if count != 1 {
                        return Err(err(format!(
                            "cannot complete reversal {id}; inspect original move {original}"
                        )));
                    }
                }
            }
        }
        tx.commit().map_err(err)?;
        Ok(())
    }
    fn open_intents(&self) -> Result<Vec<MoveRecord>> {
        self.moves(OPEN_INTENTS_SQL, [])
    }
    fn get_move(&self, id: i64) -> Result<Option<MoveRecord>> {
        Ok(self.moves("SELECT * FROM moves WHERE id=?", [id])?.pop())
    }
    fn matter_mail_location(&self, key: &MailKey) -> Result<Option<MoveRecord>> {
        Ok(self.moves("SELECT * FROM moves WHERE key=? AND json_extract(state,'$') != 'rejected' ORDER BY id DESC LIMIT 1",[&key.0])?.pop())
    }
    fn matter_mail_locations(
        &self,
        keys: &[MailKey],
    ) -> Result<std::collections::HashMap<MailKey, MoveRecord>> {
        if keys.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let mut unique: Vec<&str> = keys.iter().map(|k| k.0.as_str()).collect();
        unique.sort_unstable();
        unique.dedup();
        let mut out = std::collections::HashMap::with_capacity(unique.len());
        for chunk in unique.chunks(500) {
            let placeholders = placeholders(chunk.len());
            let sql = format!(
                "SELECT * FROM moves WHERE id IN (SELECT MAX(id) FROM moves WHERE key IN ({placeholders}) AND json_extract(state,'$') != 'rejected' GROUP BY key)"
            );
            for record in self.moves(&sql, rusqlite::params_from_iter(chunk.iter().copied()))? {
                out.insert(record.key.clone(), record);
            }
        }
        Ok(out)
    }
    fn last_move(&self, key: &MailKey) -> Result<Option<MoveRecord>> {
        Ok(self
            .moves(
                "SELECT * FROM moves WHERE key=? ORDER BY id DESC LIMIT 1",
                [&key.0],
            )?
            .pop())
    }
    fn recent_moves(&self, limit: usize) -> Result<Vec<MoveRecord>> {
        self.moves(
            "SELECT * FROM moves ORDER BY id DESC LIMIT ?",
            [i64::try_from(limit).unwrap_or(i64::MAX)],
        )
    }
    fn set_hands_off(&self, key: &MailKey, at: i64) -> Result<()> {
        self.db()?
            .execute(
                "INSERT INTO hands_off(key,at) VALUES (?,?) ON CONFLICT(key) DO NOTHING",
                params![key.0, at],
            )
            .map_err(err)?;
        Ok(())
    }
    fn set_hands_off_batch(&self, keys: &[&MailKey], at: i64) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        {
            let mut stmt = tx
                .prepare("INSERT INTO hands_off(key,at) VALUES (?,?) ON CONFLICT(key) DO NOTHING")
                .map_err(err)?;
            for key in keys {
                stmt.execute(params![key.0, at]).map_err(err)?;
            }
        }
        tx.commit().map_err(err)?;
        Ok(())
    }
    fn is_hands_off(&self, key: &MailKey) -> Result<bool> {
        self.db()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM hands_off WHERE key=?)",
                [&key.0],
                |r| r.get(0),
            )
            .map_err(err)
    }
    fn hands_off_keys(&self, keys: &[MailKey]) -> Result<std::collections::HashSet<MailKey>> {
        if keys.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        let mut unique: Vec<&str> = keys.iter().map(|k| k.0.as_str()).collect();
        unique.sort_unstable();
        unique.dedup();
        let db = self.db()?;
        let mut out = std::collections::HashSet::new();
        for chunk in unique.chunks(500) {
            let sql = hands_off_keys_sql(chunk.len());
            let mut stmt = db.prepare(&sql).map_err(err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk.iter().copied()), |r| {
                    r.get::<_, String>(0)
                })
                .map_err(err)?;
            for row in rows {
                out.insert(MailKey(row.map_err(err)?));
            }
        }
        Ok(out)
    }
    fn recent_corrections(&self, k: usize) -> Result<Vec<Correction>> {
        let db = self.db()?;
        let mut stmt = db
            .prepare(
                "SELECT m.key, m.source, m.destination, m.at, v.body, m.reverses
            FROM moves m JOIN move_verdicts v ON v.move_id=m.id
            LEFT JOIN moves original ON original.id=m.reverses
            WHERE m.state=? AND m.via IN ('cli', 'mcp')
              AND (m.reverses IS NULL OR original.via='sync')
            ORDER BY m.at DESC, m.id DESC LIMIT ?",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(
                params![
                    encode(&MoveState::Executed)?,
                    i64::try_from(k).unwrap_or(i64::MAX)
                ],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                    ))
                },
            )
            .map_err(err)?;
        rows.map(|r| {
            let (key, from, to, at, raw, reverses) = r.map_err(err)?;
            let verdict: Verdict = decode(raw)?;
            let was = match verdict.body {
                VerdictBody::Judged { kind, .. } => Some(kind),
                _ => None,
            };
            Ok(Correction {
                key: MailKey(key),
                from_addr: String::new(),
                subject: String::new(),
                was,
                now: None,
                note: format!(
                    "Owner {} from {from} to {to}; prior verdict: {}",
                    if reverses.is_some() {
                        "undid an automatic move"
                    } else {
                        "manually moved mail"
                    },
                    encode(&verdict.body)?
                ),
                at,
            })
        })
        .collect()
    }
    fn lock(&self) -> Result<Box<dyn Send>> {
        self.lock.acquire()
    }
    fn mem_lock(&self) -> Result<Box<dyn Send>> {
        self.mem_lock.acquire()
    }
}
impl Lock {
    fn acquire(&self) -> Result<Box<dyn Send>> {
        match self {
            Lock::File(path) => {
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(path)
                    .map_err(|e| {
                        err(format!(
                            "open move lock {}: {e}; check directory permissions",
                            path.display()
                        ))
                    })?;
                FileExt::lock_exclusive(&file)
                    .map_err(|e| err(format!("acquire move lock: {e}; retry the operation")))?;
                Ok(Box::new(FileGuard(file)))
            }
            Lock::Memory(gate) => {
                let mut held = gate.held.lock().map_err(err)?;
                while *held {
                    held = gate.ready.wait(held).map_err(err)?;
                }
                *held = true;
                Ok(Box::new(GateGuard(gate.clone())))
            }
        }
    }
}

#[cfg(test)]
mod calendar_tests {
    use super::*;
    fn intent() -> calendar::CalendarChange {
        calendar::CalendarChange {
            matter_edit: false,
            matter_origin: None,
            transfer_matter: None,
            restore_origin: None,
            at: None,
            set_id: None,
            id: 0,
            calendar: "private".into(),
            operation: "create".into(),
            before: None,
            proposed: None,
            mutation: None,
            undo: None,
            reverses: None,
            undone_by: None,
            rejected: false,
        }
    }
    #[test]
    fn calendar_protective_state_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("calendar.db");
        let store = SqliteStore::open(&path).unwrap();
        store.put_setting("last_run", "before").unwrap();
        drop(store);
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(
            store.get_setting("last_run").unwrap().as_deref(),
            Some("before")
        );
        let mut change = intent();
        change.id = store.begin_calendar(&change).unwrap();
        drop(store);
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(store.calendar_changes().unwrap()[0].id, change.id);
        change.mutation = Some(calendar::CalendarMutation::Unconfirmed { object_id: None });
        store.finish_calendar(&change).unwrap();
        assert!(store.finish_calendar(&change).is_err());
        assert!(store
            .calendar_change(change.id)
            .unwrap()
            .unwrap()
            .undo
            .is_none());
    }
    #[test]
    fn reversal_reservation_and_completion_are_atomic() {
        let store = SqliteStore::in_memory().unwrap();
        let mut original = intent();
        original.id = store.begin_calendar(&original).unwrap();
        original.mutation = Some(calendar::CalendarMutation::Applied {
            object_id: "object".into(),
            event: None,
        });
        original.undo = Some(calendar::CalendarUndo::Created {
            calendar: "private".into(),
            id: "object".into(),
            revision: "\"rev\"".into(),
        });
        store.finish_calendar(&original).unwrap();
        let mut reverse = intent();
        reverse.reverses = Some(original.id);
        reverse.id = store.begin_calendar(&reverse).unwrap();
        assert!(store.begin_calendar(&reverse).is_err());
        reverse.mutation = Some(calendar::CalendarMutation::Applied {
            object_id: "object".into(),
            event: None,
        });
        store.finish_calendar(&reverse).unwrap();
        assert_eq!(
            store
                .calendar_change(original.id)
                .unwrap()
                .unwrap()
                .undone_by,
            Some(reverse.id)
        );
        assert!(store.finish_calendar(&reverse).is_err());
    }
}

fn outbox_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<OutboxRecord> {
    let invalid = |column| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid persisted outbox kind or state; inspect the receipt before retrying",
            )),
        )
    };
    Ok(OutboxRecord {
        id: r.get(0)?,
        set_id: r.get(1)?,
        subject: r.get(2)?,
        kind: stagecoach_types::OutboxKind::parse(&r.get::<_, String>(3)?)
            .ok_or_else(|| invalid(3))?,
        state: OutboxState::parse(&r.get::<_, String>(4)?).ok_or_else(|| invalid(4))?,
        payload: r.get(5)?,
        backend_id: r.get(6)?,
        token_hash: r.get(7)?,
        expires: r.get(8)?,
        result: r.get(9)?,
        at: r.get(10)?,
    })
}

#[cfg(test)]
mod matter_schema_tests {
    use super::*;

    #[test]
    fn writer_reserves_wal_before_checking_set_membership() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let store = SqliteStore::open(&path).unwrap();
        let other = Connection::open(&path).unwrap();
        other.busy_timeout(Duration::ZERO).unwrap();
        let mut db = store.db().unwrap();
        let tx = write_transaction(&mut db).unwrap();
        require_open_set(&tx, Some("test")).unwrap();
        let write = "INSERT INTO settings VALUES ('second','ok')";
        let conflict = other.execute(write, []).unwrap_err();
        assert_eq!(
            conflict.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        tx.execute("INSERT INTO settings VALUES ('first','ok')", [])
            .unwrap();
        tx.commit().unwrap();
        other.execute(write, []).unwrap();
    }

    #[test]
    fn judgment_publication_retries_the_writer_before_reading_its_snapshot() {
        // Release the competing WAL writer precisely when publication asks SQLite to wait.
        thread_local! { static WRITER: std::cell::RefCell<Option<Connection>> = const { std::cell::RefCell::new(None) }; }
        fn release_writer(_: i32) -> bool {
            WRITER.with(|writer| {
                writer
                    .borrow_mut()
                    .take()
                    .is_some_and(|db| db.execute_batch("COMMIT").is_ok())
            })
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let store = SqliteStore::open(&path).unwrap();
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("BEGIN IMMEDIATE; INSERT INTO settings VALUES ('writer','committed')")
            .unwrap();
        WRITER.with(|slot| slot.replace(Some(writer)));
        store
            .db()
            .unwrap()
            .busy_handler(Some(release_writer))
            .unwrap();
        let verdict = Verdict {
            key: MailKey("test-mail".into()),
            body: VerdictBody::Unjudgeable {
                error: "test".into(),
                fail_count: 1,
                retry_after: 1,
            },
            model: "test".into(),
            policy: "test".into(),
            at: 0,
            score: None,
        };
        store.publish_judgment(&verdict, None).unwrap();
        assert_eq!(
            store.get_setting("writer").unwrap().as_deref(),
            Some("committed")
        );
        assert_eq!(store.verdict(&verdict.key).unwrap(), Some(verdict));
    }

    #[test]
    fn fresh_store_creates_all_matter_tables() {
        let store = SqliteStore::open(":memory:").unwrap();
        let db = store.db().unwrap();
        for table in ["matters", "matter_keys", "matter_mails"] {
            let count: i64 = db
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0);
        }
    }
}
