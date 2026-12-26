use serde_json::Value;
use sha2::{Digest, Sha256};
use stagecoach_types::{Attachment, BackendError, Envelope, Location, MailKey};

pub fn mail_key(message_id: Option<&str>, date: &str, from: &str, subject: &str) -> MailKey {
    if let Some(id) = message_id.and_then(crate::identity::message_id) {
        return MailKey(id);
    }
    MailKey(format!(
        "sha256:{:x}",
        Sha256::digest(format!("{date}\n{from}\n{subject}").as_bytes())
    ))
}

pub(crate) fn invalid(context: &str) -> BackendError {
    BackendError::Other(format!(
        "invalid himalaya {context} JSON; check the installed CLI version"
    ))
}

pub(crate) fn rows<'a>(v: &'a Value, key: &str) -> Result<&'a Vec<Value>, BackendError> {
    v.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| invalid(key))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    id: String,
    message_id: Option<String>,
    date: Option<String>,
    subject: Option<String>,
    #[serde(default)]
    from: Vec<Sender>,
    #[serde(default)]
    flags: Vec<Flag>,
    has_attachment: Option<bool>,
}
#[derive(serde::Deserialize)]
struct Sender {
    name: Option<String>,
    email: Option<String>,
}
#[derive(serde::Deserialize)]
struct Flag {
    iana: Option<String>,
    raw: Option<String>,
}

pub(crate) fn envelope(
    raw: &serde_json::value::RawValue,
    folder: &str,
) -> Result<Envelope, BackendError> {
    let row: Row = serde_json::from_str(raw.get()).map_err(|_| invalid("envelope"))?;
    if row.id.is_empty() {
        return Err(invalid("envelope id"));
    }
    let sender = row.from.into_iter().next();
    let date = row.date.unwrap_or_default();
    let subject = row.subject.unwrap_or_default();
    let (name, addr) = sender
        .map(|s| (s.name.unwrap_or_default(), s.email.unwrap_or_default()))
        .unwrap_or_default();
    let has_flag = |name: &str| {
        row.flags
            .iter()
            .filter_map(|flag| flag.iana.as_ref().or(flag.raw.as_ref()))
            .any(|s| s.trim_start_matches(['\\', '$']).eq_ignore_ascii_case(name))
    };
    Ok(Envelope {
        key: mail_key(row.message_id.as_deref(), &date, &addr, &subject),
        at: Location {
            folder: folder.into(),
            id: row.id,
        },
        from_name: name,
        from_addr: addr,
        date,
        subject,
        seen: has_flag("seen"),
        flagged: has_flag("flagged"),
        has_attachment: row.has_attachment.unwrap_or(true),
    })
}

fn optional_string<'a>(v: &'a Value, key: &str) -> Result<&'a str, BackendError> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(""),
        Some(Value::String(s)) => Ok(s),
        _ => Err(invalid(key)),
    }
}

pub(crate) fn list_id(message: &Value) -> Result<Option<String>, BackendError> {
    let Some(header) = message["headers"].get("listId").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let raw = header.as_str().ok_or_else(|| invalid("listId"))?;
    let mut lines = raw.lines();
    let mut value = lines.next().unwrap_or_default().to_owned();
    for continuation in lines {
        if !continuation.starts_with([' ', '\t']) {
            return Err(invalid("listId continuation"));
        }
        value.push_str(continuation);
    }
    Ok(Some(value))
}

pub(crate) fn threading_headers(
    message: &Value,
) -> Result<(Vec<MailKey>, Vec<MailKey>), BackendError> {
    match message.get("headers") {
        None => Ok((Vec::new(), Vec::new())),
        Some(headers @ Value::Object(_)) => Ok((
            thread_ids(headers, "inReplyTo")?,
            thread_ids(headers, "references")?,
        )),
        Some(_) => Err(invalid("headers")),
    }
}

fn thread_ids(headers: &Value, field: &str) -> Result<Vec<MailKey>, BackendError> {
    if headers[field].is_null() {
        return Ok(Vec::new());
    }
    let mut ids = Vec::new();
    for value in rows(headers, field)? {
        let raw = value.as_str().ok_or_else(|| invalid(field))?;
        if let Some(id) = crate::identity::message_id(raw) {
            ids.push(MailKey(id));
        }
    }
    Ok(ids)
}

/// Whether a MIME type is an image, by its essence (`image/png`, `IMAGE/SVG+xml; ...`).
fn is_image(mime: &str) -> bool {
    mime.split_once(';')
        .map_or(mime, |(essence, _)| essence)
        .trim_start()
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("image/"))
}

pub(crate) fn message_parts(v: &Value) -> Result<(String, Vec<Attachment>), BackendError> {
    let text = v.get("text").ok_or_else(|| invalid("message text"))?;
    let html = v.get("html").ok_or_else(|| invalid("message html"))?;
    let body = match (text, html) {
        (Value::String(s), Value::Null | Value::String(_)) => s.clone(),
        (Value::Null, Value::String(s)) => {
            html2text::from_read(s.as_bytes(), 100).map_err(|_| invalid("HTML body"))?
        }
        (Value::Null, Value::Null) => String::new(),
        _ => return Err(invalid("message body")),
    };
    let mut attachments = Vec::new();
    let mut ids = std::collections::HashSet::new();
    for part in rows(v, "parts")? {
        let id = part
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("part id"))?;
        if !ids.insert(id) {
            return Err(invalid("duplicate part id"));
        }
        let mime = part
            .get("mime")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("part MIME type"))?;
        match part.get("role").and_then(Value::as_str) {
            Some("body") => {}
            // An inline image (a signature logo, a banner) is part of the rendered page, not
            // something the person must open: it never counts as an unread attachment. An
            // image attached as a file, and an inline document of any other type, still does.
            Some("inline") if is_image(mime) => {}
            Some("attachment" | "inline") => attachments.push(Attachment {
                filename: optional_string(part, "filename")?.into(),
                content_type: mime.into(),
                text: None,
            }),
            _ => return Err(invalid("part role")),
        }
    }
    Ok((body, attachments))
}
