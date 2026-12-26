//! Best-effort cache for threading the most recent Sent envelopes. Reply receipts are durable separately.
use super::{decode, encode, err, write_transaction, Result, SqliteStore};
use rusqlite::{params, OptionalExtension};
use stagecoach_types::{MailKey, Message, SENT_PAGE_SIZE};

const CAPACITY: usize = SENT_PAGE_SIZE * 2;

pub(super) fn get(store: &SqliteStore, key: &MailKey) -> Result<Option<Message>> {
    let raw = store
        .db()?
        .query_row(
            "SELECT header FROM sent_headers WHERE mail_key=?",
            [&key.0],
            |r| r.get(0),
        )
        .optional()
        .map_err(err)?;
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
    put_batch(store, std::slice::from_ref(header))
}

pub(super) fn put_batch(store: &SqliteStore, headers: &[Message]) -> Result<()> {
    if headers.is_empty() {
        return Ok(());
    }
    let mut encoded = Vec::with_capacity(headers.len());
    for header in headers {
        if !header.body_text.is_empty() || !header.attachments.is_empty() {
            return Err(err(
                "only envelope and threading metadata belong in the Sent header cache",
            ));
        }
        encoded.push((&header.envelope.key.0, encode(header)?));
    }
    let mut db = store.db()?;
    let tx = write_transaction(&mut db)?;
    {
        let mut stmt = tx
            .prepare("INSERT OR REPLACE INTO sent_headers(mail_key,header) VALUES(?,?)")
            .map_err(err)?;
        for (key, raw) in &encoded {
            stmt.execute(params![key, raw]).map_err(err)?;
        }
    }
    tx.execute(
        "DELETE FROM sent_headers WHERE id <= (SELECT id FROM sent_headers ORDER BY id DESC LIMIT 1 OFFSET ?)",
        [CAPACITY],
    )
    .map_err(err)?;
    tx.commit().map_err(err)
}
