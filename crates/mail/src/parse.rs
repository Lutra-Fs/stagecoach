use mail_parser::{MessageParser, MimeHeaders, PartType};
use sha2::{Digest, Sha256};
use stagecoach_types::{Attachment, BackendError, Envelope, Location, MailKey, Message};

pub fn mail_key(message_id: Option<&str>, date: &str, from: &str, subject: &str) -> MailKey {
    if let Some(id) = message_id.and_then(crate::identity::message_id) {
        return MailKey(id);
    }
    MailKey(format!(
        "sha256:{:x}",
        Sha256::digest(format!("{date}\n{from}\n{subject}").as_bytes())
    ))
}

pub const MAX_MESSAGE: usize = 16 * 1024 * 1024;
pub(crate) fn unreadable() -> BackendError {
    BackendError::Unreadable("invalid or oversized MIME message".into())
}
pub fn parse_message(
    raw: &[u8],
    folder: &str,
    uid: u32,
    seen: bool,
    flagged: bool,
) -> Result<Message, BackendError> {
    parse(raw, folder, uid, seen, flagged, false)
}
pub(super) fn parse(
    raw: &[u8],
    folder: &str,
    uid: u32,
    seen: bool,
    flagged: bool,
    headers: bool,
) -> Result<Message, BackendError> {
    if raw.len() > MAX_MESSAGE {
        return Err(unreadable());
    }
    let parser = MessageParser::default();
    let m = if headers {
        parser.parse_headers(raw)
    } else {
        parser.parse(raw)
    }
    .ok_or_else(unreadable)?;
    if m.parts.len() > 512 {
        return Err(unreadable());
    }
    let plain = m
        .text_part(0)
        .and_then(|p| match &p.body {
            PartType::Text(t) => Some(t.as_ref()),
            _ => None,
        })
        .unwrap_or_default();
    let body_text = if plain.trim().is_empty() {
        match m.html_part(0).and_then(|p| p.text_contents()) {
            Some(html) => html2text::from_read(html.as_bytes(), 100).map_err(|_| unreadable())?,
            None => plain.to_owned(),
        }
    } else {
        plain.to_owned()
    };
    let sender = m.from().and_then(|a| a.first());
    let from_addr = sender
        .and_then(|a| a.address())
        .unwrap_or_default()
        .to_owned();
    let date = m
        .date()
        .filter(|d| d.is_valid())
        .map(|d| d.to_rfc3339())
        .unwrap_or_default();
    let subject = m.subject().unwrap_or_default().to_owned();
    let key = mail_key(
        m.header_raw("Message-ID").map(str::trim),
        &date,
        &from_addr,
        &subject,
    );
    let ids = |v: &mail_parser::HeaderValue<'_>| {
        v.as_text_list()
            .unwrap_or_default()
            .iter()
            .filter_map(|s| crate::identity::message_id(s).map(MailKey))
            .collect()
    };
    // A named inline text document can also appear among the parser's body parts.
    let attachments: Vec<_> = m
        .parts
        .iter()
        .enumerate()
        .filter_map(|(index, p)| {
            let inline = p.content_disposition().is_some_and(|d| d.is_inline());
            if !(m.attachments.contains(&(index as u32)) || inline && p.attachment_name().is_some())
            {
                return None;
            }
            let t = p.content_type();
            if t.is_some_and(|t| t.ctype().eq_ignore_ascii_case("image")) && inline {
                return None;
            }
            Some(Attachment {
                filename: p.attachment_name().unwrap_or_default().into(),
                content_type: t
                    .map(|t| format!("{}/{}", t.ctype(), t.subtype().unwrap_or_default()))
                    .unwrap_or_else(|| "application/octet-stream".into()),
                text: t
                    .filter(|t| t.ctype().eq_ignore_ascii_case("text"))
                    .and_then(|_| p.text_contents())
                    .map(str::to_owned),
            })
        })
        .collect();
    Ok(Message {
        envelope: Envelope {
            key,
            date,
            subject,
            from_addr,
            from_name: sender.and_then(|a| a.name()).unwrap_or_default().into(),
            at: Location {
                folder: folder.into(),
                id: uid.to_string(),
            },
            seen,
            flagged,
            // A header-only census conservatively flags mixed or binary mail.
            // Full reads use the actual MIME parts, excluding inline images.
            has_attachment: !attachments.is_empty()
                || headers
                    && (m.content_disposition().is_some_and(|d| d.is_attachment())
                        || m.content_type().is_some_and(|t| {
                            !t.ctype().eq_ignore_ascii_case("text")
                                && !t
                                    .subtype()
                                    .is_some_and(|s| s.eq_ignore_ascii_case("alternative"))
                        })),
        },
        attachments,
        body_text,
        list_id: m.header_raw("List-ID").map(|s| s.trim().lines().collect()),
        references: ids(m.references()),
        in_reply_to: ids(m.in_reply_to()),
    })
}

/// An oversized message is represented by its headers and bounded text sections.
pub(super) struct TextPart {
    pub path: Vec<u32>,
    pub octets: usize,
    pub html: bool,
    mime: String,
}
impl TextPart {
    pub fn decode(&self, bytes: &[u8]) -> crate::Result<String> {
        if bytes.len() != self.octets {
            return Err(unreadable());
        }
        let mut raw = self.mime.as_bytes().to_vec();
        raw.extend_from_slice(bytes);
        Ok(parse_message(&raw, "", 1, false, false)?.body_text)
    }
}
pub(super) fn sections(
    body: &imap_proto::BodyStructure<'_>,
    path: &mut Vec<u32>,
    text: &mut Vec<TextPart>,
    attachments: &mut Vec<Attachment>,
) -> crate::Result<()> {
    use imap_proto::{BodyStructure as B, ContentEncoding as E};
    if path.len() > 32 || text.len() + attachments.len() >= 512 {
        return Err(unreadable());
    }
    let (common, other) = match body {
        B::Multipart { bodies, .. } => {
            for (i, child) in bodies.iter().enumerate() {
                path.push(i as u32 + 1);
                sections(child, path, text, attachments)?;
                path.pop();
            }
            return Ok(());
        }
        B::Basic { common, other, .. }
        | B::Message { common, other, .. }
        | B::Text { common, other, .. } => (common, other),
    };
    let ty = &common.ty;
    let content_type = format!("{}/{}", ty.ty, ty.subtype).to_ascii_lowercase();
    let disposition = common.disposition.as_ref();
    let filename = disposition
        .and_then(|d| d.params.as_ref())
        .into_iter()
        .flatten()
        .find(|(k, _)| k.eq_ignore_ascii_case("filename"))
        .or_else(|| {
            ty.params
                .iter()
                .flatten()
                .find(|(k, _)| k.eq_ignore_ascii_case("name"))
        })
        .map(|(_, v)| v.to_string())
        .unwrap_or_default();
    let size = other.octets as usize;
    if matches!(content_type.as_str(), "text/plain" | "text/html")
        && filename.is_empty()
        && !disposition.is_some_and(|d| d.ty.eq_ignore_ascii_case("attachment"))
        && size <= 1024 * 1024
        && text.len() < 16
        && text.iter().map(|t| t.octets).sum::<usize>() + size <= 2 * 1024 * 1024
    {
        let encoding = match &other.transfer_encoding {
            E::Base64 => "base64",
            E::QuotedPrintable => "quoted-printable",
            E::SevenBit => "7bit",
            E::EightBit => "8bit",
            E::Binary => "binary",
            E::Other(_) => return Err(unreadable()),
        };
        let charset = ty
            .params
            .iter()
            .flatten()
            .find(|(k, _)| k.eq_ignore_ascii_case("charset"))
            .map_or("utf-8", |(_, v)| v.as_ref());
        if !charset
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        {
            return Err(unreadable());
        }
        let mime=format!("Content-Type: {content_type}; charset={charset}\r\nContent-Transfer-Encoding: {encoding}\r\n\r\n");
        text.push(TextPart {
            path: if path.is_empty() {
                vec![1]
            } else {
                path.clone()
            },
            octets: size,
            html: content_type == "text/html",
            mime,
        });
    } else {
        attachments.push(Attachment {
            filename,
            content_type,
            text: None,
        });
    }
    Ok(())
}
