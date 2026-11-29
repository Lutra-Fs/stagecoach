use super::{decode, encode, err, write_transaction, Layout, Result};
use rusqlite::{params, Connection, OptionalExtension};
use stagecoach_types::{matter::*, MailKey};

fn token(v: &impl serde::Serialize) -> Result<String> {
    serde_json::to_value(v)
        .map_err(err)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| err("invalid matter enum"))
}
fn from_token<T: serde::de::DeserializeOwned>(v: String) -> Result<T> {
    serde_json::from_value(serde_json::Value::String(v)).map_err(err)
}

pub(super) fn read(db: &Connection) -> Result<Vec<Record>> {
    let exists = |name| {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name=?)",
            [name],
            |r| r.get::<_, bool>(0),
        )
        .map_err(err)
    };
    if !exists("matters")? {
        return Ok(vec![]);
    }
    // Older read-only stores have no cache column. Project NULL so every row
    // follows the same decoding path without upgrading the database.
    let cache_column = if super::schema::has_column(db, "matters", "cache")? {
        "cache"
    } else {
        "NULL"
    };
    let mut records = Vec::new();
    let mut stmt = db.prepare(&format!(
        "SELECT uid,calendar,kind,state,open_question,mem_pointer,{cache_column} FROM matters ORDER BY uid"
    )).map_err(err)?;
    let mut rows = stmt.query([]).map_err(err)?;
    while let Some(row) = rows.next().map_err(err)? {
        let uid: String = row.get(0).map_err(err)?;
        let cache: Cache = row
            .get::<_, Option<String>>(6)
            .map_err(err)?
            .map(decode)
            .transpose()?
            .unwrap_or_default();
        let mut keys = vec![];
        let mut stmt = db
            .prepare_cached("SELECT key FROM matter_keys WHERE uid=? ORDER BY rowid")
            .map_err(err)?;
        for raw in stmt
            .query_map([&uid], |r| r.get::<_, String>(0))
            .map_err(err)?
        {
            let raw = raw.map_err(err)?;
            let (kind, value) = raw
                .split_once(':')
                .ok_or_else(|| err("invalid stored matter key"))?;
            let kind = match kind {
                "mid" => KeyKind::Mid,
                "order" => KeyKind::Order,
                "quote" => KeyKind::Quote,
                "ticket" => KeyKind::Ticket,
                "request" => KeyKind::Request,
                "survey" => KeyKind::Survey,
                _ => return Err(err("unknown matter key kind")),
            };
            keys.push(MatterKey {
                kind,
                value: value.into(),
            });
        }
        let mut stmt=db.prepare_cached("SELECT mail_key,message_id,ask,sender_domain,sent_at FROM matter_mails WHERE uid=? ORDER BY rowid").map_err(err)?;
        let mails = stmt
            .query_map([&uid], |r| {
                Ok(LinkedMail {
                    key: MailKey(r.get(0)?),
                    message_id: r.get(1)?,
                    ask: r.get(2)?,
                    sender_domain: r.get(3)?,
                    sent_at: r.get::<_, Option<String>>(4)?.and_then(|v| v.parse().ok()),
                })
            })
            .map_err(err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(err)?;
        let question = row
            .get::<_, Option<String>>(4)
            .map_err(err)?
            .map(|raw| {
                if raw.starts_with('{') {
                    decode(raw)
                } else {
                    // M1 stored the question as text. An imported unknown stays open for review.
                    Ok(QuestionKind::from_legacy_text(&raw).question(format!("{uid}:{raw}"), raw))
                }
            })
            .transpose()?;
        records.push(Record {
            matter: Matter {
                uid,
                title: cache
                    .todo
                    .as_ref()
                    .map(|e| e.title.clone())
                    .unwrap_or_default(),
                kind: from_token(row.get(2).map_err(err)?)?,
                state: from_token(row.get(3).map_err(err)?)?,
                keys,
                mails,
            },
            calendar: row.get(1).map_err(err)?,
            question,
            mem_pointer: row.get(5).map_err(err)?,
            cache,
        });
    }
    Ok(records)
}

impl super::SqliteStore {
    pub fn save_matter(&self, record: &Record) -> Result<()> {
        save(&mut *self.db()?, record)
    }

    pub fn imported_event(&self, event_id: &str) -> Result<bool> {
        use stagecoach_types::Store;
        match self.layout {
            Layout::OrderedV1 => Ok(self.get_setting(&import_key(event_id))?.is_some()),
            Layout::QueueV2 => self
                .db()?
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM matter_imports WHERE event_id=?)",
                    [event_id],
                    |r| r.get(0),
                )
                .map_err(err),
        }
    }

    /// Keep the receipt with the metadata so retry cannot resurrect an answered question.
    pub fn save_imported_matter(&self, event_id: &str, record: &Record) -> Result<()> {
        let mut db = self.db()?;
        let tx = write_transaction(&mut db)?;
        match self.layout {
            Layout::OrderedV1 => tx.execute(
                "INSERT INTO settings(key,value) VALUES(?,?)",
                params![import_key(event_id), record.matter.uid],
            ),
            Layout::QueueV2 => tx.execute(
                "INSERT INTO matter_imports(event_id,uid) VALUES(?,?)",
                params![event_id, record.matter.uid],
            ),
        }
        .map_err(err)?;
        save_in(&tx, record)?;
        tx.commit().map_err(err)
    }
}

const IMPORT_PREFIX: &str = "matters.imported.event.";
const SENT_PREFIX: &str = "matters.sent.applied.";

fn sent_receipt(uid: &str, key: &str) -> String {
    format!("{SENT_PREFIX}{}:{uid}{key}", uid.len())
}

pub(super) fn has_sent_receipt(
    store: &super::SqliteStore,
    uid: &str,
    key: &MailKey,
) -> Result<bool> {
    use stagecoach_types::Store;
    match store.layout {
        Layout::OrderedV1 => Ok(store.get_setting(&sent_receipt(uid, &key.0))?.is_some()),
        Layout::QueueV2 => store
            .db()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM matter_sent_receipts WHERE uid=? AND mail_key=?)",
                params![uid, key.0],
                |r| r.get(0),
            )
            .map_err(err),
    }
}

/// Translate length-prefixed keys using UTF-8 byte offsets, as written by v1.
pub(super) fn migrate_receipts(tx: &rusqlite::Transaction<'_>) -> Result<()> {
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

fn import_key(event_id: &str) -> String {
    format!("{IMPORT_PREFIX}{event_id}")
}

pub(super) fn save(db: &mut Connection, record: &Record) -> Result<()> {
    let tx = write_transaction(db)?;
    save_in(&tx, record)?;
    tx.commit().map_err(err)
}

const LIST_SCOPE: &str = "matters.list_scope";

pub(super) fn census(db: &mut Connection) -> Result<MatterCensus> {
    // A briefing can read while a live refresh commits on another connection.
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)
        .map_err(err)?;
    let raw: Option<String> = tx
        .query_row(
            "SELECT value FROM settings WHERE key=?",
            [LIST_SCOPE],
            |r| r.get(0),
        )
        .optional()
        .map_err(err)?;
    let calendars = raw
        .map(|raw| serde_json::from_str(&raw))
        .transpose()
        .map_err(|e| err(format!("cannot read matter list scope: {e}")))?;
    let records = read(&tx)?;
    tx.commit().map_err(err)?;
    Ok(MatterCensus { records, calendars })
}

pub(super) fn publish_census(
    db: &mut Connection,
    records: &[Record],
    calendars: &std::collections::BTreeSet<String>,
) -> Result<()> {
    let tx = write_transaction(db)?;
    for record in records {
        save_in(&tx, record)?;
    }
    tx.execute(
        "INSERT INTO settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE
         SET value=excluded.value WHERE value<>excluded.value",
        params![LIST_SCOPE, encode(calendars)?],
    )
    .map_err(err)?;
    tx.commit().map_err(err)
}
fn save_in(tx: &rusqlite::Transaction, record: &Record) -> Result<()> {
    let m = &record.matter;
    tx.execute("INSERT INTO matters(uid,calendar,kind,state,open_question,mem_pointer,cache) VALUES(?,?,?,?,?,?,?) ON CONFLICT(uid) DO UPDATE SET calendar=excluded.calendar,kind=excluded.kind,state=excluded.state,open_question=excluded.open_question,mem_pointer=excluded.mem_pointer,cache=excluded.cache",params![m.uid,record.calendar,token(&m.kind)?,token(&m.state)?,record.question.as_ref().map(encode).transpose()?,record.mem_pointer,encode(&record.cache)?]).map_err(err)?;
    for outcome in &record.cache.outcomes {
        tx.execute(
            "INSERT OR IGNORE INTO matter_deliveries(id,uid,outcome,receipt) VALUES(?,?,?,?)",
            params![outcome.id, m.uid, encode(outcome)?, outcome.receipt],
        )
        .map_err(err)?;
    }
    for key in &m.keys {
        tx.execute(
            "INSERT INTO matter_keys(key,uid) VALUES(?,?) ON CONFLICT(key) DO NOTHING",
            params![key.to_string(), m.uid],
        )
        .map_err(err)?;
    }
    for mail in &m.mails {
        tx.execute("INSERT INTO matter_mails(mail_key,uid,message_id,ask,sender_domain,sent_at) VALUES(?,?,?,?,?,?) ON CONFLICT(mail_key) DO NOTHING",params![mail.key.0,m.uid,mail.message_id,mail.ask,mail.sender_domain,mail.sent_at.map(|v|v.to_rfc3339())]).map_err(err)?;
    }
    Ok(())
}
use stagecoach_types::calendar::CalendarChange;

pub(super) fn commit(
    db: &mut Connection,
    layout: Layout,
    uid: &str,
    record: Option<&Record>,
    change: &CalendarChange,
    settled: &[i64],
) -> Result<CalendarChange> {
    let tx = write_transaction(db)?;
    super::require_open_set(&tx, change.set_id.as_deref())?;
    if let Some(original) = change.reverses {
        let result = insert_change(&tx, change)?;
        for id in std::iter::once(&original).chain(settled) {
            let raw = tx
                .query_row("SELECT body FROM calendar_changes WHERE id=?", [id], |r| {
                    r.get(0)
                })
                .map_err(err)?;
            let mut old: CalendarChange = decode(raw)?;
            if old.undone_by.is_some() {
                return Err(err("matter change already undone"));
            }
            if old.set_id == change.set_id {
                // The conditional request in the correction set is an applied reversal.
                old.reverses = Some(original);
                old.undo = None;
            } else {
                withdraw(&tx, *id)?;
                old.undone_by = Some(result.id);
            }
            tx.execute(
                "UPDATE calendar_changes SET body=?, reverses=? WHERE id=?",
                params![encode(&old)?, old.reverses, id],
            )
            .map_err(err)?;
        }
        // Replacing a snapshot also releases the keys introduced by this mail.
        for table in ["matter_mails", "matter_keys", "matters"] {
            tx.execute(&format!("DELETE FROM {table} WHERE uid=?"), [uid])
                .map_err(err)?;
        }
        if let Some(r) = record {
            save_in(&tx, r)?;
        }
        tx.commit().map_err(err)?;
        Ok(result)
    } else {
        let record = record.ok_or_else(|| err("missing matter snapshot"))?;
        if let Some(mail) = record
            .cache
            .mails
            .last()
            .filter(|m| m.folder.as_deref() == Some("Sent"))
        {
            match layout {
                Layout::OrderedV1 => tx.execute(
                    "INSERT OR IGNORE INTO settings VALUES(?, 'applied')",
                    [sent_receipt(uid, &mail.key)],
                ),
                Layout::QueueV2 => tx.execute(
                    "INSERT OR IGNORE INTO matter_sent_receipts(uid,mail_key) VALUES(?,?)",
                    params![uid, mail.key],
                ),
            }
            .map_err(err)?;
        }
        save_in(&tx, record)?;
        let result = insert_change(&tx, change)?;
        if let Some(outcome) = record.cache.outcomes.last().filter(|o| o.decision) {
            tx.execute(
                "UPDATE matter_deliveries SET receipt=? WHERE id=? AND receipt IS NULL",
                params![result.id, outcome.id],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)?;
        Ok(result)
    }
}

pub(super) fn withdraw(tx: &rusqlite::Transaction, original: i64) -> Result<()> {
    tx.execute(
        "UPDATE matter_deliveries SET withdrawn=1, finished=(space IS NULL) WHERE receipt=?",
        [original],
    )
    .map_err(err)?;
    Ok(())
}

fn insert_change(tx: &rusqlite::Transaction, change: &CalendarChange) -> Result<CalendarChange> {
    tx.execute(
        "INSERT INTO calendar_changes(body,reverses,set_id,seq,finished) VALUES('',?,?,?,1)",
        params![change.reverses, change.set_id, super::next_seq(tx)?],
    )
    .map_err(err)?;
    let mut result = change.clone();
    result.id = tx.last_insert_rowid();
    tx.execute(
        "UPDATE calendar_changes SET body=? WHERE id=?",
        params![encode(&result)?, result.id],
    )
    .map_err(err)?;
    Ok(result)
}

pub(super) fn deliveries(db: &Connection) -> Result<Vec<Delivery>> {
    let mut query = db.prepare("SELECT uid,outcome,space,pointer,withdrawn FROM matter_deliveries WHERE finished=0 ORDER BY rowid").map_err(err)?;
    let rows = query
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .map_err(err)?;
    rows.map(|row| {
        let (uid, raw, space, pointer, withdrawn) = row.map_err(err)?;
        Ok(Delivery {
            uid,
            outcome: decode(raw)?,
            space,
            pointer,
            withdrawn,
        })
    })
    .collect()
}

pub(super) fn finish_delivery(
    db: &mut Connection,
    delivery: &Delivery,
    space: &str,
    pointer: &str,
) -> Result<()> {
    let tx = write_transaction(db)?;
    let withdrawal = delivery.withdrawn && delivery.pointer.is_some();
    let changed = tx.execute("UPDATE matter_deliveries SET pointer=?2, finished=(withdrawn=0 OR ?3) WHERE id=?1 AND finished=0 AND space=?4",
        params![delivery.outcome.id,pointer,withdrawal,space]).map_err(err)?;
    if changed != 0 {
        let mut record = read(&tx)?
            .into_iter()
            .find(|r| r.matter.uid == delivery.uid);
        if let Some(r) = record.as_mut() {
            r.cache.outcomes.retain(|o| o.id != delivery.outcome.id);
            r.mem_pointer = Some(pointer.into());
            r.cache.mem_space = Some(space.into());
            save_in(&tx, r)?;
        }
    }
    tx.commit().map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_question_formats_preserve_occurrence_and_allowed_answers() {
        let store = super::super::SqliteStore::in_memory().unwrap();
        let mut db = store.db().unwrap();
        let deleted = "The to-do was deleted: not doing it, or deleted by mistake?";
        for (raw, id, kind, answers) in [
            (
                deleted.to_owned(),
                format!("m:{deleted}"),
                QuestionKind::DeletedTodo,
                vec![Answer::Cancel, Answer::Restore],
            ),
            (
                "Imported wording".into(),
                "m:Imported wording".into(),
                QuestionKind::TurnChange,
                vec![Answer::Wait, Answer::KeepOpen],
            ),
            (
                serde_json::json!({"id":"previous","text":deleted,"answers":["cancel"]})
                    .to_string(),
                "previous".into(),
                QuestionKind::DeletedTodo,
                vec![Answer::Cancel],
            ),
            (
                serde_json::json!({"id":"new","kind":"turn_change","text":deleted,"answers":["keep_open"]}).to_string(),
                "new".into(),
                QuestionKind::TurnChange,
                vec![Answer::KeepOpen],
            ),
        ] {
            db.execute("INSERT OR REPLACE INTO matters(uid,calendar,kind,state,open_question) VALUES ('m','Tasks','user_action','open',?)", [&raw]).unwrap();
            let record = read(&db).unwrap().pop().unwrap();
            let question = record.question.as_ref().unwrap();
            assert_eq!(question.kind, kind);
            assert_eq!(question.prompt.id, id);
            assert_eq!(question.prompt.answers, answers);

            save(&mut db, &record).unwrap();
            let stored: String = db.query_row("SELECT open_question FROM matters WHERE uid='m'", [], |row| row.get(0)).unwrap();
            let stored: serde_json::Value = serde_json::from_str(&stored).unwrap();
            assert_eq!(stored["kind"], serde_json::to_value(kind).unwrap());
            assert_eq!(read(&db).unwrap()[0].question, record.question);
        }
    }

    #[test]
    fn reads_matter_rows_before_and_after_the_cache_column_was_added() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "
            CREATE TABLE matters(uid, calendar, kind, state, open_question, mem_pointer);
            CREATE TABLE matter_keys(uid, key);
            CREATE TABLE matter_mails(uid, mail_key, message_id, ask, sender_domain, sent_at);
            INSERT INTO matters VALUES ('one','Tasks','user_action','open','Review?',NULL);
        ",
        )
        .unwrap();
        let before = read(&db).unwrap().pop().unwrap();
        assert!(before.cache.todo.is_none());
        assert_eq!(before.question.unwrap().prompt.id, "one:Review?");

        db.execute_batch("ALTER TABLE matters ADD COLUMN cache TEXT")
            .unwrap();
        assert!(read(&db).unwrap()[0].cache.todo.is_none());
        db.execute("UPDATE matters SET cache = 'invalid'", [])
            .unwrap();
        assert!(read(&db).is_err());
    }
}
