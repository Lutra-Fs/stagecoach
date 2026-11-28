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

pub(crate) fn envelope(v: &Value, folder: &str) -> Result<Envelope, BackendError> {
    let id = v
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("envelope id"))?;
    let date = optional_string(v, "date")?;
    let subject = optional_string(v, "subject")?;
    let senders = v
        .get("from")
        .map(|x| x.as_array().ok_or_else(|| invalid("sender")))
        .transpose()?;
    let first = senders.and_then(|a| a.first());
    let from_addr = first
        .map(|x| optional_string(x, "email"))
        .transpose()?
        .unwrap_or_default();
    let from_name = first
        .map(|x| optional_string(x, "name"))
        .transpose()?
        .unwrap_or_default();
    let flags = v
        .get("flags")
        .map(|x| x.as_array().ok_or_else(|| invalid("flags")))
        .transpose()?;
    let has_flag = |name: &str| {
        flags.is_some_and(|fs| {
            fs.iter().any(|f| {
                f.get("iana")
                    .and_then(Value::as_str)
                    .or_else(|| f.get("raw").and_then(Value::as_str))
                    .is_some_and(|s| s.trim_start_matches(['\\', '$']).eq_ignore_ascii_case(name))
            })
        })
    };
    let attachment = match v.get("hasAttachment") {
        Some(Value::Bool(b)) => *b,
        // Unknown must not authorize an automatic move.
        None | Some(Value::Null) => true,
        _ => return Err(invalid("attachment flag")),
    };
    Ok(Envelope {
        key: mail_key(
            Some(optional_string(v, "messageId")?),
            date,
            from_addr,
            subject,
        ),
        at: Location {
            folder: folder.into(),
            id: id.into(),
        },
        from_name: from_name.into(),
        from_addr: from_addr.into(),
        subject: subject.into(),
        date: date.into(),
        seen: has_flag("seen"),
        flagged: has_flag("flagged"),
        has_attachment: attachment,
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
