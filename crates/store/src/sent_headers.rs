//! Best-effort cache for threading the most recent Sent envelopes. Reply receipts are durable separately.
use super::{decode, encode, err, write_transaction, Layout, Result, SqliteStore};
use rusqlite::{params, OptionalExtension, Transaction};
use stagecoach_types::{MailKey, Message, Store, SENT_PAGE_SIZE};

const PREFIX: &str = "matters.sent.header.";
const CAPACITY: usize = SENT_PAGE_SIZE * 2;

pub(super) fn get(store: &SqliteStore, key: &MailKey) -> Result<Option<Message>> {
    let raw = match store.layout {
        Layout::OrderedV1 => store.get_setting(&format!("{PREFIX}{}", key.0))?,
        Layout::QueueV2 => store
            .db()?
            .query_row(
                "SELECT header FROM sent_headers WHERE mail_key=?",
                [&key.0],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)?,
    };
    raw.map(|value| {
        let message: Message = decode(value)?;
        if message.envelope.key != *key {
            return Err(err("cached Sent header has a different mail key"));
        }
        Ok(message)
    })
    .transpose()
}

pub(super) fn put(store: &SqliteStore, header: &Message) -> Result<()> {
    if !header.body_text.is_empty() || !header.attachments.is_empty() {
        return Err(err(
            "only envelope and threading metadata belong in the Sent header cache",
        ));
    }
    let key = &header.envelope.key.0;
    let raw = encode(header)?;
    match store.layout {
        Layout::OrderedV1 => store.put_setting(&format!("{PREFIX}{key}"), &raw),
        Layout::QueueV2 => {
            let mut db = store.db()?;
            let tx = write_transaction(&mut db)?;
            tx.execute(
                "INSERT OR REPLACE INTO sent_headers(mail_key,header) VALUES(?,?)",
                params![key, raw],
            )
            .map_err(err)?;
            tx.execute(
                "DELETE FROM sent_headers WHERE id <=
                (SELECT id FROM sent_headers ORDER BY id DESC LIMIT 1 OFFSET ?)",
                [CAPACITY],
            )
            .map_err(err)?;
            tx.commit().map_err(err)
        }
    }
}

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("CREATE TABLE sent_headers(id INTEGER PRIMARY KEY, mail_key TEXT NOT NULL UNIQUE, header TEXT NOT NULL);").map_err(err)?;
    // Keys outside the two most recently populated pages are disposable. Never copy message contents from a legacy cache.
    let mut stmt = tx
        .prepare(
            "SELECT mail_key,value FROM (SELECT rowid,substr(key,length(?1)+1) AS mail_key,value
        FROM settings WHERE key GLOB ?1 || '*' ORDER BY rowid DESC LIMIT ?2) ORDER BY rowid",
        )
        .map_err(err)?;
    let mut rows = stmt.query(params![PREFIX, CAPACITY]).map_err(err)?;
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
    tx.execute("DELETE FROM settings WHERE key GLOB ? || '*'", [PREFIX])
        .map_err(err)?;
    Ok(())
}
