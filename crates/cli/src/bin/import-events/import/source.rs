use rusqlite::{Connection, OpenFlags, Result};
use stagecoach_matters::message_id_str;
use stagecoach_types::{matter::*, MailKey};
use std::path::Path;

pub(super) struct LegacyEvent {
    pub id: String,
    pub title: String,
    pub uid: Option<String>,
    pub keys: Vec<MatterKey>,
    pub mails: Vec<LinkedMail>,
    pub question: Option<String>,
    pub mem_ref: Option<String>,
}

pub(super) fn read(path: &Path) -> Result<Vec<LegacyEvent>> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tx = db.transaction()?;
    // Older event stores predate the question, Mem and Reminders migrations.
    let column = |name: &str| -> Result<String> {
        let exists = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('events') WHERE name=?)",
            [name],
            |row| row.get::<_, bool>(0),
        )?;
        Ok(if exists { name } else { "NULL" }.into())
    };
    let linked: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='event_reminders')",
        [],
        |row| row.get(0),
    )?;
    let uid = if linked {
        "(SELECT uid FROM event_reminders WHERE event_id=events.id AND state='linked')"
    } else {
        "NULL"
    };
    let sql = format!(
        "SELECT id,title,{uid},{},{} FROM events WHERE state IN ('open','snoozed') ORDER BY id",
        column("question")?,
        column("mem_ref")?
    );
    let mut events = tx.prepare(&sql)?;
    let mut keys = tx.prepare("SELECT key FROM event_keys WHERE event_id=? ORDER BY key")?;
    let mut mails = tx.prepare(
        "SELECT item_key,message_id,ask FROM event_mails WHERE event_id=? ORDER BY item_key",
    )?;
    let mut rows = events.query([])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let mut event_keys = Vec::new();
        for raw in keys.query_map([&id], |r| r.get::<_, String>(0))? {
            let raw = raw?;
            let Some((prefix, value)) = raw.split_once(':') else {
                continue;
            };
            let kind = match prefix {
                "mid" => KeyKind::Mid,
                "order" => KeyKind::Order,
                "ticket" => KeyKind::Ticket,
                "quote" => KeyKind::Quote,
                "request" => KeyKind::Request,
                "survey" => KeyKind::Survey,
                _ => continue,
            };
            event_keys.push(MatterKey {
                kind,
                value: value.into(),
            });
        }
        let mails = mails
            .query_map([&id], |r| {
                let item: String = r.get(0)?;
                let raw: Option<String> = r.get(1)?;
                let mid = raw.as_deref().and_then(message_id_str).map(str::to_owned);
                Ok(LinkedMail {
                    key: MailKey(mid.clone().unwrap_or(item)),
                    message_id: mid,
                    ask: r.get(2)?,
                    sender_domain: None,
                    sent_at: None,
                })
            })?
            .collect::<Result<Vec<_>>>()?;
        result.push(LegacyEvent {
            id,
            title: row.get(1)?,
            uid: row.get(2)?,
            keys: event_keys,
            mails,
            question: row.get(3)?,
            mem_ref: row.get(4)?,
        });
    }
    Ok(result)
}
