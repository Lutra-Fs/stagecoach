use super::{decode, encode, err, placeholders, write_transaction, Result};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use stagecoach_types::{matter::*, MailKey};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub(super) const SELECT_MATTER_KEYS_BY_UID_SQL: &str =
    "SELECT key FROM matter_keys WHERE uid=? ORDER BY rowid";
pub(super) const DELETE_MATTER_KEYS_BY_UID_SQL: &str = "DELETE FROM matter_keys WHERE uid=?";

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

fn parse_matter_key(raw: &str) -> Result<MatterKey> {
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
    Ok(MatterKey {
        kind,
        value: value.into(),
    })
}

fn map_mail_row(r: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<LinkedMail> {
    Ok(LinkedMail {
        key: MailKey(r.get(offset)?),
        message_id: r.get(offset + 1)?,
        ask: r.get(offset + 2)?,
        sender_domain: r.get(offset + 3)?,
        sent_at: r
            .get::<_, Option<String>>(offset + 4)?
            .and_then(|v| v.parse().ok()),
    })
}

fn map_matter_row(row: &rusqlite::Row<'_>) -> Result<Record> {
    let uid: String = row.get(0).map_err(err)?;
    let cache: Cache = row
        .get::<_, Option<String>>(6)
        .map_err(err)?
        .map(decode)
        .transpose()?
        .unwrap_or_default();
    let question = row
        .get::<_, Option<String>>(4)
        .map_err(err)?
        .map(decode)
        .transpose()?;
    Ok(Record {
        matter: Matter {
            uid,
            title: cache
                .todo
                .as_ref()
                .map(|e| e.title.clone())
                .unwrap_or_default(),
            kind: from_token(row.get(2).map_err(err)?)?,
            state: from_token(row.get(3).map_err(err)?)?,
            keys: Vec::new(),
            mails: Vec::new(),
        },
        calendar: row.get(1).map_err(err)?,
        question,
        mem_pointer: row.get(5).map_err(err)?,
        cache,
    })
}

pub(super) fn read(db: &Connection) -> Result<Vec<Record>> {
    let mut records = Vec::new();
    let mut by_uid = HashMap::new();
    {
        let mut stmt = db
            .prepare(
                "SELECT uid,calendar,kind,state,open_question,mem_pointer,cache FROM matters ORDER BY uid",
            )
            .map_err(err)?;
        let mut rows = stmt.query([]).map_err(err)?;
        while let Some(row) = rows.next().map_err(err)? {
            let record = map_matter_row(row)?;
            let idx = records.len();
            by_uid.insert(record.matter.uid.clone(), idx);
            records.push(record);
        }
    }
    if records.is_empty() {
        return Ok(records);
    }
    {
        let mut stmt = db
            .prepare_cached("SELECT uid,key FROM matter_keys ORDER BY rowid")
            .map_err(err)?;
        let mut rows = stmt.query([]).map_err(err)?;
        while let Some(row) = rows.next().map_err(err)? {
            let uid: String = row.get(0).map_err(err)?;
            if let Some(&idx) = by_uid.get(&uid) {
                let raw: String = row.get(1).map_err(err)?;
                records[idx].matter.keys.push(parse_matter_key(&raw)?);
            }
        }
    }
    {
        let mut stmt = db
            .prepare_cached(
                "SELECT uid,mail_key,message_id,ask,sender_domain,sent_at FROM matter_mails ORDER BY rowid",
            )
            .map_err(err)?;
        let mut rows = stmt.query([]).map_err(err)?;
        while let Some(row) = rows.next().map_err(err)? {
            let uid: String = row.get(0).map_err(err)?;
            if let Some(&idx) = by_uid.get(&uid) {
                records[idx]
                    .matter
                    .mails
                    .push(map_mail_row(row, 1).map_err(err)?);
            }
        }
    }
    Ok(records)
}

pub(super) fn read_one(db: &Connection, uid: &str) -> Result<Option<Record>> {
    let mut stmt = db
        .prepare_cached(
            "SELECT uid,calendar,kind,state,open_question,mem_pointer,cache FROM matters WHERE uid=?",
        )
        .map_err(err)?;
    let mut rows = stmt.query([uid]).map_err(err)?;
    let Some(row) = rows.next().map_err(err)? else {
        return Ok(None);
    };
    let mut record = map_matter_row(row)?;
    drop(rows);
    drop(stmt);

    let mut key_stmt = db
        .prepare_cached(SELECT_MATTER_KEYS_BY_UID_SQL)
        .map_err(err)?;
    for raw in key_stmt
        .query_map([uid], |r| r.get::<_, String>(0))
        .map_err(err)?
    {
        let raw = raw.map_err(err)?;
        record.matter.keys.push(parse_matter_key(&raw)?);
    }

    let mut mail_stmt = db
        .prepare_cached(
            "SELECT mail_key,message_id,ask,sender_domain,sent_at FROM matter_mails WHERE uid=? ORDER BY rowid",
        )
        .map_err(err)?;
    record.matter.mails = mail_stmt
        .query_map([uid], |r| map_mail_row(r, 0))
        .map_err(err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(err)?;

    Ok(Some(record))
}

impl super::SqliteStore {
    #[cfg(any(test, feature = "testing"))]
    pub fn save_matter(&self, record: &Record) -> Result<()> {
        save(&mut *self.db()?, record)
    }
}

pub(super) fn has_sent_receipt(
    store: &super::SqliteStore,
    uid: &str,
    key: &MailKey,
) -> Result<bool> {
    store
        .db()?
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM matter_sent_receipts WHERE uid=? AND mail_key=?)",
            params![uid, key.0],
            |r| r.get(0),
        )
        .map_err(err)
}

#[cfg(any(test, feature = "testing"))]
pub(super) fn save(db: &mut Connection, record: &Record) -> Result<()> {
    let tx = write_transaction(db)?;
    save_in(&tx, record)?;
    tx.commit().map_err(err)
}

const LIST_SCOPE: &str = "matters.list_scope";

pub(super) fn list_scope(db: &Connection) -> Result<BTreeSet<String>> {
    let raw: Option<String> = db
        .query_row(
            "SELECT value FROM settings WHERE key=?",
            [LIST_SCOPE],
            |r| r.get(0),
        )
        .optional()
        .map_err(err)?;
    raw.map(|raw| serde_json::from_str(&raw))
        .transpose()
        .map_err(|e| err(format!("cannot read matter list scope: {e}")))
        .map(|calendars| calendars.unwrap_or_default())
}

pub(super) fn census(db: &mut Connection) -> Result<MatterCensus> {
    // A briefing can read while a live refresh commits on another connection.
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)
        .map_err(err)?;
    let calendars = list_scope(&tx)?;
    let records = read(&tx)?;
    tx.commit().map_err(err)?;
    Ok(MatterCensus { records, calendars })
}

/// Records bound to one to-do uid. The to-do uid lives inside the cached snapshot, which no
/// index covers: one pass over that column narrows the candidates, then each record is read by
/// its key. The Rust filter decides; the SQL only keeps the pass from loading keys and mails.
pub(super) fn matters_for_todo(db: &mut Connection, todo_uid: &str) -> Result<Vec<Record>> {
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)
        .map_err(err)?;
    let uids = tx
        .prepare_cached(
            "SELECT uid FROM matters WHERE COALESCE(json_extract(cache,'$.todo.uid'), uid)=?",
        )
        .map_err(err)?
        .query_map([todo_uid], |r| r.get::<_, String>(0))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    let mut records = Vec::with_capacity(uids.len());
    for uid in &uids {
        if let Some(record) = read_one(&tx, uid)? {
            records.push(record);
        }
    }
    tx.commit().map_err(err)?;
    Ok(records)
}

pub(super) fn matter_for_mail(db: &Connection, key: &MailKey) -> Result<Option<String>> {
    db.query_row(
        "SELECT uid FROM matter_mails WHERE mail_key=?",
        [&key.0],
        |r| r.get(0),
    )
    .optional()
    .map_err(err)
}

pub(super) fn matters_with_keys(
    db: &Connection,
    keys: &[MatterKey],
) -> Result<Vec<(String, State)>> {
    let unique: BTreeSet<String> = keys.iter().map(ToString::to_string).collect();
    let unique: Vec<&String> = unique.iter().collect();
    // One entry per matter, across every key and chunk that found it.
    let mut out: BTreeMap<String, State> = BTreeMap::new();
    for chunk in unique.chunks(500) {
        let sql = format!(
            "SELECT m.uid, m.state FROM matter_keys k JOIN matters m ON m.uid=k.uid WHERE k.key IN ({})",
            placeholders(chunk.len())
        );
        let mut stmt = db.prepare(&sql).map_err(err)?;
        let rows = stmt
            .query_map(params_from_iter(chunk), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(err)?;
        for row in rows {
            let (uid, state) = row.map_err(err)?;
            out.insert(uid, from_token(state)?);
        }
    }
    Ok(out.into_iter().collect())
}

/// Whether an applied, standing to-do create exists for one of these uids. Receipt bodies are
/// JSON without an index on the to-do uid, so this is one pass over the receipts: the uid is
/// compared against the whole identity list at once, so a long thread costs the same.
pub(super) fn has_verified_todo_create(db: &Connection, uids: &[String]) -> Result<bool> {
    let unique: BTreeSet<&String> = uids.iter().collect();
    let unique: Vec<&String> = unique.into_iter().collect();
    for chunk in unique.chunks(500) {
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM calendar_changes \
             WHERE json_extract(body,'$.mutation.event.uid') IN ({}) \
               AND json_extract(body,'$.operation')='create' \
               AND json_extract(body,'$.proposed.event.component')='todo' \
               AND json_extract(body,'$.mutation.state')='applied' \
               AND json_extract(body,'$.undone_by') IS NULL \
               AND COALESCE(json_extract(body,'$.rejected'),0)=0)",
            placeholders(chunk.len())
        );
        let found: bool = db
            .prepare(&sql)
            .map_err(err)?
            .query_row(params_from_iter(chunk), |r| r.get(0))
            .map_err(err)?;
        if found {
            return Ok(true);
        }
    }
    Ok(false)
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
        for sql in [
            "DELETE FROM matter_mails WHERE uid=?",
            DELETE_MATTER_KEYS_BY_UID_SQL,
            "DELETE FROM matters WHERE uid=?",
        ] {
            tx.execute(sql, [uid]).map_err(err)?;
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
            tx.execute(
                "INSERT OR IGNORE INTO matter_sent_receipts(uid,mail_key) VALUES(?,?)",
                params![uid, mail.key],
            )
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
        "INSERT INTO calendar_changes(body,reverses,set_id,seq,finished) VALUES('{}',?,?,?,1)",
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
        let mut record = read_one(&tx, &delivery.uid)?;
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
    fn reads_empty_cache_and_refuses_corrupt_cache() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "
            CREATE TABLE matters(uid, calendar, kind, state, open_question, mem_pointer, cache);
            CREATE TABLE matter_keys(uid, key);
            CREATE TABLE matter_mails(uid, mail_key, message_id, ask, sender_domain, sent_at);
            INSERT INTO matters VALUES ('one','Tasks','user_action','open',NULL,NULL,NULL);
        ",
        )
        .unwrap();
        let before = read(&db).unwrap().pop().unwrap();
        assert!(before.cache.todo.is_none());
        assert!(before.question.is_none());

        assert!(read(&db).unwrap()[0].cache.todo.is_none());
        assert!(read_one(&db, "one").unwrap().unwrap().cache.todo.is_none());
        assert!(read_one(&db, "missing").unwrap().is_none());
        db.execute("UPDATE matters SET cache = 'invalid'", [])
            .unwrap();
        assert!(read(&db).is_err());
        assert!(read_one(&db, "one").is_err());
    }

    #[test]
    fn read_and_read_one_match_preserve_order_and_ignore_orphans() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "
            CREATE TABLE matters(uid, calendar, kind, state, open_question, mem_pointer, cache);
            CREATE TABLE matter_keys(uid, key);
            CREATE TABLE matter_mails(uid, mail_key, message_id, ask, sender_domain, sent_at);
            ",
        )
        .unwrap();

        // Empty table returns early without error.
        assert!(read(&db).unwrap().is_empty());
        assert!(read_one(&db, "a-uid").unwrap().is_none());

        db.execute_batch(
            "
            INSERT INTO matters VALUES ('b-uid','Waiting','waiting','done',NULL,'ptr-b',NULL);
            INSERT INTO matters VALUES ('a-uid','Tasks','user_action','open',NULL,'ptr-a',NULL);

            INSERT INTO matter_keys VALUES ('b-uid', 'order:B-1');
            INSERT INTO matter_keys VALUES ('a-uid', 'ticket:A-1');
            INSERT INTO matter_keys VALUES ('orphan-uid', 'invalid-no-colon');
            INSERT INTO matter_keys VALUES ('a-uid', 'mid:A-2');
            INSERT INTO matter_keys VALUES ('b-uid', 'quote:B-2');

            INSERT INTO matter_mails VALUES ('b-uid', 'mb-1', '<mb-1@x>', 'ask-b1', 'b.test', NULL);
            INSERT INTO matter_mails VALUES ('a-uid', 'ma-1', '<ma-1@x>', 'ask-a1', 'a.test', NULL);
            INSERT INTO matter_mails VALUES ('orphan-uid', 'mo-1', '<mo-1@x>', NULL, 'o.test', NULL);
            INSERT INTO matter_mails VALUES ('a-uid', 'ma-2', '<ma-2@x>', NULL, 'a.test', NULL);
            ",
        )
        .unwrap();

        let all = read(&db).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].matter.uid, "a-uid");
        assert_eq!(all[1].matter.uid, "b-uid");

        assert_eq!(
            all[0].matter.keys,
            vec![
                MatterKey {
                    kind: KeyKind::Ticket,
                    value: "A-1".into(),
                },
                MatterKey {
                    kind: KeyKind::Mid,
                    value: "A-2".into(),
                },
            ]
        );
        assert_eq!(
            all[1].matter.keys,
            vec![
                MatterKey {
                    kind: KeyKind::Order,
                    value: "B-1".into(),
                },
                MatterKey {
                    kind: KeyKind::Quote,
                    value: "B-2".into(),
                },
            ]
        );
        assert_eq!(
            all[0]
                .matter
                .mails
                .iter()
                .map(|m| m.key.0.as_str())
                .collect::<Vec<_>>(),
            vec!["ma-1", "ma-2"]
        );
        assert_eq!(
            all[1]
                .matter
                .mails
                .iter()
                .map(|m| m.key.0.as_str())
                .collect::<Vec<_>>(),
            vec!["mb-1"]
        );

        for expected in &all {
            let single = read_one(&db, &expected.matter.uid)
                .unwrap()
                .expect("matter should exist");
            assert_eq!(single.matter.uid, expected.matter.uid);
            assert_eq!(single.matter.kind, expected.matter.kind);
            assert_eq!(single.matter.state, expected.matter.state);
            assert_eq!(single.matter.keys, expected.matter.keys);
            assert_eq!(single.matter.mails, expected.matter.mails);
            assert_eq!(single.calendar, expected.calendar);
            assert_eq!(single.mem_pointer, expected.mem_pointer);
        }
        assert!(read_one(&db, "orphan-uid").unwrap().is_none());

        // Invalid key attached to a real matter must still fail both read and read_one.
        db.execute("INSERT INTO matter_keys VALUES ('a-uid', 'bogus:123')", [])
            .unwrap();
        assert!(read(&db).is_err());
        assert!(read_one(&db, "a-uid").is_err());
    }
}
