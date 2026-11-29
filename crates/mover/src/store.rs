use fs2::FileExt;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Serialize};
use stagecoach_types::{
    anyhow_free::{Result, StoreError},
    *,
};
use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

#[path = "matter_store.rs"]
mod matter_store;

const ORDERED_V1_SCHEMA: &str = "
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

fn err(e: impl std::fmt::Display) -> StoreError {
    StoreError(e.to_string())
}
/// The typed outbox states. Stored as these strings (never `Expired`: a lapsed pending row
/// reads as expired without a write). One place owns every transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxState {
    /// Prepared and waiting for the person; still confirmable until `expires`.
    Pending,
    /// The claim committed and submission may be in flight. Never replayed.
    Sending,
    /// Submission accepted.
    Confirmed,
    /// Submission outcome unknown. Never replayed.
    Unverified,
    Discarded,
    Rejected,
    Saving,
    Saved,
    Deleting,
    Deleted,
}
impl OutboxState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Sending => "sending",
            Self::Confirmed => "confirmed",
            Self::Unverified => "unverified",
            Self::Discarded => "discarded",
            Self::Rejected => "rejected",
            Self::Saving => "saving",
            Self::Saved => "saved",
            Self::Deleting => "deleting",
            Self::Deleted => "deleted",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "pending" => Self::Pending,
            "sending" => Self::Sending,
            "confirmed" => Self::Confirmed,
            "unverified" => Self::Unverified,
            "discarded" => Self::Discarded,
            "rejected" => Self::Rejected,
            "saving" => Self::Saving,
            "saved" => Self::Saved,
            "deleting" => Self::Deleting,
            "deleted" => Self::Deleted,
            _ => return None,
        })
    }
    /// An outcome that is not final and not merely waiting: a step whose backend answer
    /// never came, so the write may still be in flight. (`Pending` is not uncertain: it is
    /// waiting for the person, and discarding it is always safe.)
    pub fn is_uncertain(&self) -> bool {
        matches!(
            self,
            Self::Sending | Self::Saving | Self::Deleting | Self::Unverified
        )
    }
    /// Nothing more will happen to this row.
    pub fn is_final(&self) -> bool {
        matches!(
            self,
            Self::Confirmed | Self::Unverified | Self::Discarded | Self::Rejected | Self::Deleted
        )
    }
    /// A submission that went out or may have gone out; it can never be taken back.
    pub fn is_submitted(&self) -> bool {
        matches!(self, Self::Confirmed | Self::Unverified | Self::Sending)
    }
}
/// Every allowed transition, in one place. `claim` is the atomic token-checked claim of a
/// pending row; `finish` closes a step whose expected state was committed before the backend
/// was touched.
pub enum OutboxTransition {
    Claim(OutboxState),
    Finish { from: OutboxState, to: OutboxState },
}
impl OutboxTransition {
    fn allowed(from: OutboxState, to: OutboxState) -> bool {
        use OutboxState::*;
        matches!(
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
        )
    }
    pub fn claim(state: &str) -> Result<OutboxState> {
        let to = OutboxState::parse(state)
            .filter(|s| matches!(s, OutboxState::Sending | OutboxState::Discarded))
            .ok_or_else(|| err("invalid outbox claim state"))?;
        Self::Finish {
            from: OutboxState::Pending,
            to,
        }
        .check()?;
        Ok(to)
    }
    pub fn finish(expected: &str, state: &str) -> Result<(OutboxState, OutboxState)> {
        let from = OutboxState::parse(expected)
            .ok_or_else(|| err("unknown outbox state in the store; recreate the database"))?;
        let to = OutboxState::parse(state).ok_or_else(|| err("invalid outbox finish state"))?;
        let transition = Self::Finish { from, to };
        transition.check()?;
        Ok((from, to))
    }
    fn check(&self) -> Result<()> {
        let (from, to) = match self {
            Self::Claim(to) => (OutboxState::Pending, *to),
            Self::Finish { from, to } => (*from, *to),
        };
        if !Self::allowed(from, to) {
            return Err(err(format!(
                "outbox state cannot move from {} to {}; inspect changes before retrying",
                from.as_str(),
                to.as_str()
            )));
        }
        Ok(())
    }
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
/// One global sequence for every protective change row, taken inside the same transaction as
/// the insert. `changes()` returns rows newest-first by it: that is the order they were made,
/// which is the order an undo walk reverses (wall-clock seconds cannot order a set whose
/// writes share a second, and row ids are not comparable across tables).
fn require_open_set(tx: &rusqlite::Transaction, set: Option<&str>) -> Result<()> {
    let closed: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM outbox WHERE set_id=? AND kind='set')",
            [set],
            |r| r.get(0),
        )
        .map_err(err)?;
    if closed {
        return Err(err("this change set was closed for undo"));
    }
    Ok(())
}

fn next_seq(tx: &rusqlite::Transaction<'_>) -> Result<i64> {
    let next: i64 = tx
        .query_row("SELECT next FROM change_seq WHERE slot=0", [], |r| r.get(0))
        .map_err(err)?;
    tx.execute("UPDATE change_seq SET next=next+1 WHERE slot=0", [])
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
        db.busy_timeout(Duration::from_secs(5)).map_err(err)?;
        Self::check_version(&db)?;
        Ok(Self {
            db: Mutex::new(db),
            mem_lock: Lock::Memory(Arc::new(Gate::default())),
            lock: Lock::Memory(Arc::new(Gate::default())),
        })
    }

    fn check_version(db: &Connection) -> Result<()> {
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
        if version != 1 || legacy {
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
        Ok(())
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

    fn in_memory() -> Result<Self> {
        Self::initialize(
            Connection::open_in_memory().map_err(err)?,
            Lock::Memory(Arc::new(Gate::default())),
        )
    }

    fn initialize(mut db: Connection, lock: Lock) -> Result<Self> {
        db.busy_timeout(Duration::from_secs(5)).map_err(err)?;
        db.pragma_update(None, "journal_mode", "WAL").map_err(err)?;
        db.pragma_update(None, "synchronous", "FULL").map_err(err)?;
        let tx = write_transaction(&mut db)?;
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
        if version == 0 && empty {
            tx.execute_batch(ORDERED_V1_SCHEMA).map_err(err)?;
        } else {
            Self::check_version(&tx)?;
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
            if !matter_store::has_column(&tx, table, column)? {
                tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))
                    .map_err(err)?;
            }
        }
        tx.execute_batch("CREATE INDEX IF NOT EXISTS pending_matter_inputs ON verdicts(id) WHERE matter_input IS NOT NULL").map_err(err)?;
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
}

fn insert_outbox_row(tx: &rusqlite::Transaction<'_>, r: &OutboxRecord) -> Result<()> {
    // A closed set (an undo walk has read it to undo it) accepts no new confirmable
    // item. The check shares this insert's immediate transaction, so it cannot
    // interleave with a walk writing the marker: whichever commits first decides —
    // a row inserted before the marker is in the walk's snapshot (read after the
    // marker) and gets discarded; a row inserted after the marker is refused here.
    if matches!(
        OutboxState::parse(&r.state),
        Some(OutboxState::Pending | OutboxState::Saving)
    ) {
        let closed: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM outbox WHERE set_id=?1 AND kind='set')",
                [&r.set_id],
                |row| row.get(0),
            )
            .map_err(err)?;
        if closed {
            return Err(err(format!(
                "an undo of change set {} has run; prepare new items in a new set",
                r.set_id
            )));
        }
    }
    if r.kind == "set" {
        // Closing a set invalidates all its pending confirmations. A subject
        // may only do that when it owns the outbox rows the walk will affect.
        let foreign: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM outbox WHERE set_id=?1 AND subject<>?2 AND kind<>'set' AND state='pending')",
                params![r.set_id, r.subject],
                |row| row.get(0),
            ).map_err(err)?;
        if foreign {
            return Err(err(
                "cannot close a set containing another owner's pending confirmation",
            ));
        }
    }
    // The closure marker is idempotent: undoing a set twice writes it once.
    let sql = if r.kind == "set" {
        "INSERT OR IGNORE INTO outbox VALUES (?,?,?,?,?,?,?,?,?,?,?,?)"
    } else {
        "INSERT INTO outbox VALUES (?,?,?,?,?,?,?,?,?,?,?,?)"
    };
    tx.execute(
        sql,
        params![
            r.id,
            r.set_id,
            r.subject,
            r.kind,
            r.state,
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
    fn publish_judgment(&self, verdict: &Verdict, input: Option<(&Message, &str)>) -> Result<()> {
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        let input = input.filter(|_| matches!(verdict.body, VerdictBody::Judged { .. }));
        let set = input.map(|(_, set)| set);
        require_open_set(&tx, set)?;
        tx.execute(
            "UPDATE verdicts SET matter_input=NULL WHERE key=? AND matter_input IS NOT NULL",
            [&verdict.key.0],
        )
        .map_err(err)?;
        tx.execute(
            "INSERT INTO verdicts(key,body,matter_input,matter_set) VALUES(?,?,?,?)",
            params![
                verdict.key.0,
                encode(verdict)?,
                input.map(|(mail, _)| encode(mail)).transpose()?,
                set
            ],
        )
        .map_err(err)?;
        tx.commit().map_err(err)
    }
    fn handoff_matter_mail(&self, key: &MailKey) -> Result<()> {
        self.db()?
            .execute(
                "UPDATE verdicts SET matter_set=NULL WHERE key=? AND matter_input IS NOT NULL",
                [&key.0],
            )
            .map_err(err)?;
        Ok(())
    }
    fn matter_inputs(&self) -> Result<Vec<(Message, Verdict, Option<String>)>> {
        let db = self.db()?;
        if !matter_store::has_column(&db, "verdicts", "matter_input")? {
            return Ok(vec![]);
        }
        let mut stmt = db
            .prepare(
                if matter_store::has_column(&db,"verdicts","matter_set")? {"SELECT matter_input,body,matter_set FROM verdicts WHERE matter_input IS NOT NULL ORDER BY id"} else {"SELECT matter_input,body,NULL FROM verdicts WHERE matter_input IS NOT NULL ORDER BY id"},
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(err)?;
        rows.map(|r| {
            let (m, v, set) = r.map_err(err)?;
            Ok((decode(m)?, decode(v)?, set))
        })
        .collect()
    }
    fn finish_matter_mail(&self, key: &MailKey) -> Result<()> {
        self.db()?
            .execute(
                "UPDATE verdicts SET matter_input=NULL WHERE key=? AND matter_input IS NOT NULL",
                [&key.0],
            )
            .map_err(err)?;
        Ok(())
    }
    fn matters(&self) -> Result<Vec<matter::Record>> {
        matter_store::read(&*self.db()?)
    }
    fn save_matter(&self, record: &matter::Record) -> Result<()> {
        matter_store::save(&mut *self.db()?, record)
    }
    fn changes(&self, set_id: Option<&str>, subject: &str) -> Result<Vec<ChangeRecord>> {
        let db = self.db()?;
        let mut stmt = db.prepare("WITH records(kind,set_id,at,seq,id,body) AS (
          SELECT 'move',set_id,at,seq,id,json_object('id',id,'set_id',set_id,'label',label,'key',key,'from',source,'to',destination,'via',via,'state',json(state),'undone_by',undone_by,'reverses',reverses,'at',at) FROM moves WHERE set_id IS NOT NULL
          UNION ALL SELECT 'calendar',set_id,at,seq,id,body FROM calendar_changes WHERE set_id IS NOT NULL
          UNION ALL SELECT 'outbox',set_id,at,seq,id,json_object('id',id,'set_id',set_id,'subject',subject,'kind',kind,'state',state,'payload',payload,'backend_id',backend_id,'token_hash',NULL,'expires',expires,'result',result,'at',at) FROM outbox WHERE subject=?2 AND kind<>'set'
        ), recent AS (SELECT set_id FROM records GROUP BY set_id ORDER BY MAX(seq) DESC, set_id DESC LIMIT 20)
        SELECT kind,body FROM records WHERE (?1 IS NOT NULL AND set_id=?1) OR (?1 IS NULL AND set_id IN (SELECT set_id FROM recent)) OR (?1 IS NULL AND kind='outbox' AND id IN (SELECT id FROM records WHERE kind='outbox' AND json_extract(body,'$.state')='pending' AND json_extract(body,'$.expires')>unixepoch()
          AND NOT EXISTS (SELECT 1 FROM outbox closed WHERE closed.set_id=records.set_id AND closed.kind='set')
          ORDER BY at DESC,id DESC LIMIT 20)) ORDER BY seq DESC").map_err(err)?;
        let rows = stmt
            .query_map(params![set_id, subject], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(err)?;
        rows.map(|r| {
            let (kind, body) = r.map_err(err)?;
            match kind.as_str() {
                "move" => decode(body).map(ChangeRecord::Move),
                "calendar" => decode(body).map(ChangeRecord::Calendar),
                _ => decode(body).map(ChangeRecord::Outbox),
            }
        })
        .collect()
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
        if replacement.kind != "send" || replacement.state != OutboxState::Pending.as_str() {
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
        state: &str,
    ) -> Result<bool> {
        let target = OutboxTransition::claim(state)?;
        Ok(self
            .db()?
            .execute(
                "UPDATE outbox AS item SET state=?1,token_hash=NULL
            WHERE id=?2 AND subject=?3 AND token_hash=?4 AND expires>?5 AND state='pending'
            AND (?1<>'sending' OR NOT EXISTS (
                SELECT 1 FROM outbox closed WHERE closed.set_id=item.set_id AND closed.kind='set'
            ))",
                params![target.as_str(), id, subject, token_hash, now],
            )
            .map_err(err)?
            == 1)
    }
    fn finish_outbox(
        &self,
        id: &str,
        expected: &str,
        state: &str,
        backend_id: Option<&str>,
        result: Option<&str>,
    ) -> Result<()> {
        let (from, to) = OutboxTransition::finish(expected, state)?;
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
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM calendar_changes WHERE reverses=?)",
                    [id],
                    |r| r.get(0),
                )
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
            .query_row("SELECT body FROM calendar_changes WHERE id=?", [id], |r| {
                r.get::<_, String>(0)
            })
            .optional()
            .map_err(err)?
            .map(decode)
            .transpose()
    }
    fn calendar_changes(&self) -> Result<Vec<calendar::CalendarChange>> {
        let db = self.db()?;
        let mut stmt = db
            .prepare("SELECT body FROM calendar_changes ORDER BY id")
            .map_err(err)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(err)?;
        rows.map(|r| decode(r.map_err(err)?)).collect()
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
        key: &MailKey,
        from: &str,
        to: &str,
        via: &str,
        at: i64,
        reverses: Option<i64>,
        set_id: Option<&str>,
        label: Option<&str>,
    ) -> Result<i64> {
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        if reverses.is_none() {
            require_open_set(&tx, set_id)?;
        }
        if let Some(original) = reverses {
            let valid: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM moves WHERE id=? AND key=? AND source=? AND destination=?
                 AND state=? AND undone_by IS NULL
                 AND NOT EXISTS(SELECT 1 FROM moves reverse WHERE reverse.reverses=moves.id AND reverse.state=?))",
                params![original, key.0, to, from, encode(&MoveState::Executed)?, encode(&MoveState::Intent)?],
                |r| r.get(0)).map_err(err)?;
            if !valid {
                return Err(err(format!("cannot reverse move {original}; inspect its state, folders and pending reversals")));
            }
        }
        // Unscoped callers still get a durable singleton set in the same insert.
        // Capture publication order in the intent transaction; verdict timestamps may
        // predate their publication (run-start times and score-only retries).
        tx.execute(
            "INSERT INTO moves(key,source,destination,via,state,at,reverses,verdict_id,set_id,label,seq)
             VALUES (?1,?2,?3,?4,?5,?6,?7,(SELECT MAX(id) FROM verdicts WHERE key=?1),COALESCE(?8,'move-' || lower(hex(randomblob(16)))),?9,?)",
            params![
                key.0,
                from,
                to,
                via,
                encode(&MoveState::Intent)?,
                at,
                reverses, set_id, label, next_seq(&tx)?
            ],
        )
        .map_err(err)?;
        let id = tx.last_insert_rowid();
        tx.commit().map_err(err)?;
        Ok(id)
    }
    fn record_rejected(
        &self,
        key: &MailKey,
        from: &str,
        to: &str,
        via: &str,
        at: i64,
        set_id: Option<&str>,
        label: Option<&str>,
    ) -> Result<i64> {
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        tx.execute(
            "INSERT INTO moves(key,source,destination,via,state,at,set_id,label,seq) VALUES (?,?,?,?,?,?,COALESCE(?,'move-' || lower(hex(randomblob(16)))),?,?)",
            params![key.0, from, to, via, encode(&MoveState::Rejected)?, at, set_id, label, next_seq(&tx)?],
        )
        .map_err(err)?;
        let id = tx.last_insert_rowid();
        tx.commit().map_err(err)?;
        Ok(id)
    }
    fn finish_move(&self, id: i64, state: MoveState) -> Result<()> {
        if state == MoveState::Intent {
            return Err(err(
                "cannot finish a move as Intent; choose a terminal state",
            ));
        }
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        let count = tx
            .execute(
                "UPDATE moves SET state=? WHERE id=? AND state=?",
                params![encode(&state)?, id, encode(&MoveState::Intent)?],
            )
            .map_err(err)?;
        if count != 1 {
            return Err(err(format!(
                "move {id} is missing or already finished; inspect the move log"
            )));
        }
        let reverses: Option<i64> = tx
            .query_row("SELECT reverses FROM moves WHERE id=?", [id], |r| r.get(0))
            .map_err(err)?;
        if let (MoveState::Executed, Some(original)) = (state, reverses) {
            let count = tx
                .execute(
                    "UPDATE moves SET undone_by=? WHERE id=? AND undone_by IS NULL AND state=?",
                    params![id, original, encode(&MoveState::Executed)?],
                )
                .map_err(err)?;
            if count != 1 {
                return Err(err(format!(
                    "cannot complete reversal {id}; inspect original move {original}"
                )));
            }
        }
        tx.commit().map_err(err)?;
        Ok(())
    }
    fn open_intents(&self) -> Result<Vec<MoveRecord>> {
        self.moves(
            "SELECT * FROM moves WHERE state=? ORDER BY id",
            [encode(&MoveState::Intent)?],
        )
    }
    fn get_move(&self, id: i64) -> Result<Option<MoveRecord>> {
        Ok(self.moves("SELECT * FROM moves WHERE id=?", [id])?.pop())
    }
    fn matter_mail_location(&self, key: &MailKey) -> Result<Option<MoveRecord>> {
        Ok(self.moves("SELECT * FROM moves WHERE key=? AND json_extract(state,'$') != 'rejected' ORDER BY id DESC LIMIT 1",[&key.0])?.pop())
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
    fn is_hands_off(&self, key: &MailKey) -> Result<bool> {
        self.db()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM hands_off WHERE key=?)",
                [&key.0],
                |r| r.get(0),
            )
            .map_err(err)
    }
    fn recent_corrections(&self, k: usize) -> Result<Vec<Correction>> {
        let db = self.db()?;
        let mut stmt = db
            .prepare(
                "SELECT m.key, m.source, m.destination, m.at, v.body, m.reverses
            FROM moves m JOIN verdicts v ON v.id=m.verdict_id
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

/// Isolated in-memory Store with exactly the same SQL semantics as the disk store.
/// No files are created. Its operation lock is shared by threads using this instance.
pub struct MemStore(SqliteStore);
impl MemStore {
    pub fn new() -> Self {
        Self(SqliteStore::in_memory().expect("initialize in-memory SQLite store"))
    }
}
impl Default for MemStore {
    fn default() -> Self {
        Self::new()
    }
}
macro_rules! delegate {
    ($(fn $name:ident(&self $(, $arg:ident: $ty:ty)*) -> $ret:ty; )*) => {
        impl Store for MemStore { $(fn $name(&self $(, $arg: $ty)*) -> $ret { self.0.$name($($arg),*) })* }
    };
}
delegate! {
    fn commit_matter_changes(&self,uid:&str,record:Option<&matter::Record>,change:&calendar::CalendarChange,settled:&[i64])->Result<calendar::CalendarChange>;
    fn matter_deliveries(&self)->Result<Vec<matter::Delivery>>;
    fn claim_matter_delivery(&self,id:&str,space:&str)->Result<bool>;
    fn finish_matter_delivery(&self,delivery:&matter::Delivery,space:&str,pointer:&str)->Result<()>;
    fn publish_judgment(&self, verdict:&Verdict,input:Option<(&Message,&str)>)->Result<()>;
    fn matter_inputs(&self)->Result<Vec<(Message,Verdict,Option<String>)>>;
    fn handoff_matter_mail(&self,key:&MailKey)->Result<()>;
    fn matter_mail_location(&self,key:&MailKey)->Result<Option<MoveRecord>>;

    fn finish_matter_mail(&self,key:&MailKey)->Result<()>;
    fn matters(&self) -> Result<Vec<matter::Record>>;
    fn save_matter(&self, record: &matter::Record) -> Result<()>;
    fn changes(&self, set_id: Option<&str>, subject: &str) -> Result<Vec<ChangeRecord>>;
    fn insert_outbox(&self, record: &OutboxRecord) -> Result<()>;
    fn replace_pending_mail(&self, original: &str, token_hash: &[u8], now: i64, replacement: &OutboxRecord) -> Result<()>;
    fn outbox(&self, id: &str) -> Result<Option<OutboxRecord>>;
    fn list_outbox(&self, set_id: Option<&str>, subject: &str) -> Result<Vec<OutboxRecord>>;
    fn claim_outbox(&self, id: &str, subject: &str, token_hash: &[u8], now: i64, state: &str) -> Result<bool>;
    fn finish_outbox(&self, id: &str, expected: &str, state: &str, backend_id: Option<&str>, result: Option<&str>) -> Result<()>;
    fn begin_calendar(&self, change: &calendar::CalendarChange) -> Result<i64>;
    fn confirm_matter_step(&self,change:&calendar::CalendarChange)->Result<()>;
    fn finish_calendar(&self, change: &calendar::CalendarChange) -> Result<()>;
    fn calendar_change(&self, id: i64) -> Result<Option<calendar::CalendarChange>>;
    fn calendar_changes(&self) -> Result<Vec<calendar::CalendarChange>>;
    fn get_setting(&self, key: &str) -> Result<Option<String>>;
    fn put_setting(&self, key: &str, value: &str) -> Result<()>;
    fn verdict(&self, key: &MailKey) -> Result<Option<Verdict>>;
    fn put_verdict(&self, v: &Verdict) -> Result<()>;
    fn unjudgeable(&self) -> Result<Vec<Verdict>>;
    fn begin_move(&self, key: &MailKey, from: &str, to: &str, via: &str, at: i64, reverses: Option<i64>, set_id: Option<&str>, label: Option<&str>) -> Result<i64>;
    fn finish_move(&self, id: i64, state: MoveState) -> Result<()>;
    fn open_intents(&self) -> Result<Vec<MoveRecord>>;
    fn get_move(&self, id: i64) -> Result<Option<MoveRecord>>;
    fn last_move(&self, key: &MailKey) -> Result<Option<MoveRecord>>;
    fn record_rejected(&self, key: &MailKey, from: &str, to: &str, via: &str, at: i64, set_id: Option<&str>, label: Option<&str>) -> Result<i64>;
    fn recent_moves(&self, limit: usize) -> Result<Vec<MoveRecord>>;
    fn set_hands_off(&self, key: &MailKey, at: i64) -> Result<()>;
    fn is_hands_off(&self, key: &MailKey) -> Result<bool>;
    fn recent_corrections(&self, k: usize) -> Result<Vec<Correction>>;
    fn mem_lock(&self) -> Result<Box<dyn Send>>;
    fn lock(&self) -> Result<Box<dyn Send>>;
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let store = MemStore::new();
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

fn closure_id(set_id: &str) -> String {
    format!("set-{set_id}")
}

pub fn set_is_closed(store: &dyn Store, set_id: &str) -> Result<bool> {
    Ok(store
        .outbox(&closure_id(set_id))?
        .is_some_and(|row| row.kind == "set" && row.set_id == set_id))
}

/// Close a change set: an undo walk is about to read it to undo it, so from now on no new
/// confirmable outbox row may join it (see `insert_outbox`). The mark is a `kind='set'`
/// outbox row — durable protective state in the same table, hidden from `changes()` — and
/// it is written *before* the walk's snapshot, so any pending row that committed earlier
/// is in that snapshot and gets discarded.
pub fn close_set(store: &dyn Store, set_id: &str, subject: &str, at: i64) -> Result<()> {
    store.insert_outbox(&OutboxRecord {
        id: closure_id(set_id),
        set_id: set_id.into(),
        subject: subject.into(),
        kind: "set".into(),
        state: OutboxState::Discarded.as_str().into(),
        payload: String::new(),
        backend_id: None,
        token_hash: None,
        expires: 0,
        result: None,
        at,
    })
}

fn outbox_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<OutboxRecord> {
    Ok(OutboxRecord {
        id: r.get(0)?,
        set_id: r.get(1)?,
        subject: r.get(2)?,
        kind: r.get(3)?,
        state: r.get(4)?,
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

    #[test]
    fn ordered_v1_gains_matter_tables_and_keeps_its_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ordered-v1.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(ORDERED_V1_SCHEMA).unwrap();
        db.execute_batch(
            r#"
            INSERT INTO verdicts(key,body) VALUES ('k','first'), ('k','second');
            INSERT INTO settings VALUES ('policy','owner policy'), ('cursor','48');
            INSERT INTO hands_off VALUES ('k',42);
            INSERT INTO moves(key,source,destination,via,state,at,set_id,seq)
                VALUES ('k','Inbox','Archive','sync','"Executed"',42,'S',1);
            INSERT INTO calendar_changes(body,set_id,seq) VALUES ('{"uid":"todo"}','S',2);
            INSERT INTO outbox(id,set_id,subject,kind,state,payload,expires,at,seq)
                VALUES ('draft','S','owner','draft','saved','content',55,42,3);
            UPDATE change_seq SET next=4;
        "#,
        )
        .unwrap();
        // Compare all columns, including generated identifiers and the next undo sequence.
        let tables = [
            "verdicts",
            "settings",
            "hands_off",
            "moves",
            "calendar_changes",
            "outbox",
            "change_seq",
            "sqlite_sequence",
        ];
        for table in tables {
            db.execute_batch(&format!(
                "CREATE TEMP TABLE old_{table} AS SELECT * FROM {table}"
            ))
            .unwrap();
        }
        let reader = SqliteStore::open_read_only(&path).unwrap();
        assert_eq!(
            reader.get_setting("policy").unwrap().as_deref(),
            Some("owner policy")
        );
        assert!(reader
            .put_setting("policy", "replacement")
            .unwrap_err()
            .0
            .contains("readonly"));
        drop(reader);
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM sqlite_master WHERE name IN ('matters', 'matter_keys', 'matter_mails')",
                [], |r| r.get::<_, i64>(0)
            ).unwrap(),
            0
        );
        let assert_history = || {
            for table in tables {
                let old = format!("old_{table}");
                for (a, b) in [(table, old.as_str()), (old.as_str(), table)] {
                    let columns = if table == "verdicts" {
                        "id,key,body"
                    } else {
                        "*"
                    };
                    let sql = format!(
                        "SELECT COUNT(*) FROM (SELECT {columns} FROM {a} EXCEPT SELECT {columns} FROM {b})"
                    );
                    assert_eq!(
                        db.query_row(&sql, [], |r| r.get::<_, i64>(0)).unwrap(),
                        0,
                        "{a}"
                    );
                }
            }
        };
        drop(SqliteStore::open(&path).unwrap());
        assert_history();
        db.execute_batch(
            "
            INSERT INTO matters(uid,calendar,kind,state,open_question,mem_pointer) VALUES ('one','Tasks','user_action','open','Done?','mem1'),
                                      ('two','Waiting','waiting','done',NULL,NULL);
            INSERT INTO matter_keys VALUES ('mid:abc','one');
            INSERT INTO matter_mails(mail_key,uid,message_id,ask,sent_at,sender_domain)
                VALUES ('key','one','abc','','2026-11-24T12:00:00Z','example.test'),
                       ('news','two',NULL,NULL,NULL,NULL);
            ",
        )
        .unwrap();

        let reopened = SqliteStore::open(&path).unwrap();
        assert!(reopened.matter_inputs().unwrap().is_empty());
        assert_history();
        let db = reopened.db().unwrap();
        for (sql, constraint) in [
            ("INSERT INTO matter_keys VALUES ('mid:abc','two')", rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY),
            ("INSERT INTO matter_mails(mail_key,uid) VALUES ('key','two')", rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY),
            ("INSERT INTO matter_mails(mail_key,uid,message_id) VALUES ('different','two','abc')", rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE),
        ] {
            let error = db.execute(sql, []).unwrap_err();
            assert_eq!(error.sqlite_error().unwrap().extended_code, constraint);
        }
        assert_eq!(
            db.query_row("SELECT uid FROM matter_keys WHERE key='mid:abc'", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "one"
        );
        assert_eq!(
            text_rows(&db, "SELECT uid,calendar,kind,state,open_question,mem_pointer FROM matters ORDER BY uid"),
            [
                [Some("one"),Some("Tasks"),Some("user_action"),Some("open"),Some("Done?"),Some("mem1")],
                [Some("two"),Some("Waiting"),Some("waiting"),Some("done"),None,None],
            ].map(|row| row.map(|v| v.map(str::to_owned)))
        );
        assert_eq!(
            text_rows(&db, "SELECT mail_key,uid,message_id,ask,sent_at,sender_domain FROM matter_mails ORDER BY mail_key"),
            [
                [Some("key"),Some("one"),Some("abc"),Some(""),Some("2026-11-24T12:00:00Z"),Some("example.test")],
                [Some("news"),Some("two"),None,None,None,None],
            ].map(|row| row.map(|v| v.map(str::to_owned)))
        );
    }

    fn text_rows(db: &Connection, sql: &str) -> Vec<Vec<Option<String>>> {
        let mut stmt = db.prepare(sql).unwrap();
        let columns = stmt.column_count();
        stmt.query_map([], |row| {
            (0..columns).map(|column| row.get(column)).collect()
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }
}
