use super::{parse, service, BackendError, Config, Envelope, Message, Result, INBOX};
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use imap_proto::{
    AttributeValue as Attr, Capability, MailboxDatum as Data, NameAttribute, Response, Status,
};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    sync::Arc,
};

trait Socket: Read + Write + Send {}
impl<T: Read + Write + Send> Socket for T {}
pub(super) struct Session {
    stream: BufReader<Box<dyn Socket>>,
    tag: u64,
    folders: Option<Vec<String>>,
    capabilities: Option<HashSet<String>>,
}
pub(super) fn message_id_search(key: &str) -> Result<String> {
    Ok(format!("HEADER Message-ID {}", quote(key)?))
}
fn quote(value: &str) -> Result<String> {
    if value.contains(['\0', '\r', '\n']) {
        return Err(BackendError::Other("invalid IMAP argument".into()));
    }
    Ok(format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}
pub(super) fn uid(value: &str) -> Result<u32> {
    value
        .parse::<u32>()
        .ok()
        .filter(|n| *n != 0 && n.to_string() == value)
        .ok_or_else(|| BackendError::Other("invalid IMAP UID".into()))
}

// RFC 3501 modified UTF-7 is used only on the wire.
pub fn encode_mailbox(name: &str) -> Result<String> {
    if name.trim().is_empty() || name.contains(char::is_control) {
        return Err(BackendError::Other("invalid mailbox".into()));
    }
    let mut out = String::new();
    for part in name.split_inclusive(|c: char| c.is_ascii()) {
        let (unicode, ascii) =
            part.split_at(part.len() - usize::from(part.ends_with(|c: char| c.is_ascii())));
        if !unicode.is_empty() {
            let bytes: Vec<_> = unicode.encode_utf16().flat_map(u16::to_be_bytes).collect();
            out.push_str(&format!(
                "&{}-",
                STANDARD_NO_PAD.encode(bytes).replace('/', ",")
            ));
        }
        out.push_str(if ascii == "&" { "&-" } else { ascii });
    }
    Ok(out)
}
fn mailbox(name: &str) -> Result<String> {
    quote(&encode_mailbox(name)?)
}
fn decode(mut name: &str) -> Result<String> {
    if name.eq_ignore_ascii_case(INBOX) {
        return Ok(INBOX.into());
    }
    let mut out = String::new();
    while let Some((plain, rest)) = name.split_once('&') {
        out.push_str(plain);
        let (code, tail) = rest.split_once('-').ok_or_else(service)?;
        if code.is_empty() {
            out.push('&')
        } else {
            let bytes = STANDARD_NO_PAD
                .decode(code.replace(',', "/"))
                .map_err(|_| service())?;
            let (chunks, remainder) = bytes.as_chunks::<2>();
            if !remainder.is_empty() {
                return Err(service());
            }
            let units: Vec<_> = chunks.iter().map(|&b| u16::from_be_bytes(b)).collect();
            out.push_str(&String::from_utf16(&units).map_err(|_| service())?);
        }
        name = tail;
    }
    out.push_str(name);
    Ok(out)
}

pub(super) fn criteria(query: &str) -> Result<String> {
    if query.contains(['\r', '\n', '\0']) {
        return Err(BackendError::Other("invalid search query".into()));
    }
    let mut terms = vec![];
    for term in query.split(" and ") {
        let (field, value) = term.trim().split_once(' ').unwrap_or(("", term.trim()));
        let value = value.trim();
        let key = field.to_ascii_uppercase();
        terms.push(match key.as_str() {
            "FROM" | "TO" | "SUBJECT" | "BODY" => format!("{key} {}", quote(value)?),
            "BEFORE" | "AFTER" => {
                let date = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
                    .map_err(|_| BackendError::Other("expected YYYY-MM-DD".into()))?;
                let op = if key == "AFTER" { "SINCE" } else { "BEFORE" };
                format!("{op} {}", date.format("%d-%b-%Y"))
            }
            _ => format!("TEXT {}", quote(term.trim())?),
        });
    }
    let prefix = if query.is_ascii() {
        ""
    } else {
        "CHARSET UTF-8 "
    };
    Ok(format!("{prefix}{}", terms.join(" ")))
}
impl Session {
    pub fn connect(cfg: &Config) -> Result<Self> {
        let (user, pass) = cfg.credentials()?;
        let addresses = (cfg.imap_host.as_str(), cfg.imap_port)
            .to_socket_addrs()
            .map_err(|_| service())?;
        let socket = addresses
            .into_iter()
            .find_map(|a| TcpStream::connect_timeout(&a, cfg.timeout()).ok())
            .ok_or_else(service)?;
        socket
            .set_read_timeout(Some(cfg.timeout()))
            .map_err(|_| service())?;
        socket
            .set_write_timeout(Some(cfg.timeout()))
            .map_err(|_| service())?;
        #[cfg(feature = "testing")]
        if cfg.imap_host == "127.0.0.1" {
            return Self::login(socket, &user, &pass);
        }
        let tls = ClientConfig::builder()
            .with_root_certificates(RootCertStore::from_iter(
                webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
            ))
            .with_no_client_auth();
        let conn = ClientConnection::new(
            Arc::new(tls),
            cfg.imap_host.clone().try_into().map_err(|_| service())?,
        )
        .map_err(|_| service())?;
        Self::login(StreamOwned::new(conn, socket), &user, &pass)
    }
    fn login(socket: impl Socket + 'static, user: &str, pass: &str) -> Result<Self> {
        let mut s = Self {
            stream: BufReader::new(Box::new(socket)),
            tag: 0,
            folders: None,
            capabilities: None,
        };
        if !matches!(
            s.response()?.0,
            Response::Data {
                status: Status::Ok,
                ..
            }
        ) {
            return Err(service());
        }
        s.command(&format!("LOGIN {} {}", quote(user)?, quote(pass)?))?;
        Ok(s)
    }
    // Read exactly one response, including any literals. Never scan MIME data for tags.
    fn response(&mut self) -> Result<(Response<'static>, usize)> {
        const MAX: usize = parse::MAX_MESSAGE + 65536;
        let mut buf = Vec::new();
        loop {
            let start = buf.len();
            if self
                .stream
                .by_ref()
                .take((MAX - start) as u64)
                .read_until(b'\n', &mut buf)
                .map_err(|_| service())?
                == 0
                || !buf[start..].ends_with(b"\r\n")
            {
                return Err(service());
            }
            if let Ok(([], response)) = Response::parse(&buf) {
                return Ok((response.into_owned(), buf.len()));
            }
            let line = &buf[start..buf.len() - 2];
            let size = line
                .strip_suffix(b"}")
                .and_then(|l| l.rsplit(|b| *b == b'{').next())
                .and_then(|n| std::str::from_utf8(n).ok()?.parse::<usize>().ok())
                .ok_or_else(service)?;
            if size > parse::MAX_MESSAGE || size > MAX - buf.len() {
                return Err(parse::unreadable());
            }
            let pos = buf.len();
            buf.resize(pos + size, 0);
            self.stream
                .read_exact(&mut buf[pos..])
                .map_err(|_| service())?;
        }
    }
    fn command(&mut self, cmd: &str) -> Result<Vec<Response<'static>>> {
        self.request(cmd, None)
    }
    fn request(&mut self, cmd: &str, mut literal: Option<&[u8]>) -> Result<Vec<Response<'static>>> {
        self.tag += 1;
        let tag = format!("A{}", self.tag);
        let stream = self.stream.get_mut();
        stream
            .write_all(format!("{tag} {cmd}\r\n").as_bytes())
            .and_then(|_| stream.flush())
            .map_err(|_| service())?;
        let mut rows = vec![];
        // Bound aggregate memory even when a peer sends unsolicited responses.
        let mut budget = 32 * 1024 * 1024usize;
        loop {
            let (response, bytes) = self.response()?;
            budget = budget.checked_sub(bytes).ok_or_else(service)?;
            if rows.len() >= 100_000 {
                return Err(service());
            }
            match response {
                Response::Done {
                    tag: t,
                    status: Status::Ok,
                    ..
                } if t.0 == tag && literal.is_none() => return Ok(rows),
                Response::Done { .. }
                | Response::Data {
                    status: Status::Bye,
                    ..
                } => return Err(service()),
                Response::Continue(_) => {
                    let data = literal.take().ok_or_else(service)?;
                    let stream = self.stream.get_mut();
                    stream
                        .write_all(data)
                        .and_then(|_| stream.write_all(b"\r\n"))
                        .and_then(|_| stream.flush())
                        .map_err(|_| service())?;
                }
                r => rows.push(r),
            }
        }
    }
    pub fn open(&mut self, folder: &str, write: bool) -> Result<u32> {
        let mode = if write { "SELECT" } else { "EXAMINE" };
        self.command(&format!("{mode} {}", mailbox(folder)?))?
            .into_iter()
            .find_map(|r| match r {
                Response::MailboxData(Data::Exists(n)) => Some(n),
                _ => None,
            })
            .ok_or_else(service)
    }
    pub fn folders(&mut self) -> Result<Vec<String>> {
        if let Some(rows) = &self.folders {
            return Ok(rows.clone());
        }
        let rows = self
            .command("LIST \"\" \"*\"")?
            .into_iter()
            .filter_map(|r| match r {
                Response::MailboxData(Data::List(l))
                    if !l.name_attributes.contains(&NameAttribute::NoSelect) =>
                {
                    Some(decode(&l.name))
                }
                _ => None,
            })
            .collect::<Result<Vec<_>>>()?;
        self.folders = Some(rows.clone());
        Ok(rows)
    }
    fn search(&mut self, criteria: &str) -> Result<Vec<u32>> {
        let mut rows = self
            .command(&format!("UID SEARCH {criteria}"))?
            .into_iter()
            .filter_map(|r| match r {
                Response::MailboxData(Data::Search(ids)) => Some(ids),
                _ => None,
            });
        let mut ids = rows.next().ok_or_else(service)?;
        ids.sort_unstable_by(|a, b| b.cmp(a));
        if rows.next().is_some() || ids.contains(&0) || ids.windows(2).any(|w| w[0] == w[1]) {
            return Err(service());
        }
        Ok(ids)
    }
    fn fetch(
        &mut self,
        folder: &str,
        ids: &[u32],
        section: &str,
    ) -> Result<HashMap<u32, Result<Message>>> {
        let headers = !section.is_empty();
        let mut messages = HashMap::new();
        let command = format!("UID FETCH {} (UID FLAGS BODY.PEEK[{section}])", set(ids));
        for row in self.command(&command)? {
            let Response::Fetch(_, attrs) = row else {
                continue;
            };
            let (mut uid, mut flags, mut body) = (None, None, None);
            for attr in attrs {
                match attr {
                    Attr::Uid(n) if uid.is_none() => uid = Some(n),
                    Attr::Flags(v) if flags.is_none() => flags = Some(v),
                    Attr::BodySection {
                        data,
                        index: None,
                        section,
                    } if body.is_none() && section.is_some() == headers => body = Some(data),
                    Attr::Uid(_) | Attr::Flags(_) | Attr::BodySection { .. } => {
                        return Err(service())
                    }
                    _ => {}
                }
            }
            // Servers can interleave unsolicited flags-only updates with FETCH.
            let Some(body) = body else { continue };
            let id = uid.ok_or_else(service)?;
            if !ids.contains(&id) || messages.contains_key(&id) {
                return Err(service());
            }
            let flags = flags.ok_or_else(service)?;
            let has = |flag: &str| flags.iter().any(|f| f.eq_ignore_ascii_case(flag));
            let parsed = body.ok_or_else(parse::unreadable).and_then(|raw| {
                parse::parse(&raw, folder, id, has("\\Seen"), has("\\Flagged"), headers)
            });
            messages.insert(id, parsed);
        }
        Ok(messages)
    }
    pub fn page(
        &mut self,
        folder: &str,
        criteria: &str,
        limit: usize,
        tolerant: bool,
        count: u32,
    ) -> Result<(Vec<Envelope>, usize)> {
        let mut ids = self.search(criteria)?;
        if criteria == "ALL" && limit == usize::MAX && ids.len() != count as usize {
            return Err(service());
        }
        ids.truncate(limit);
        let mut rows = vec![];
        let mut skipped = 0;
        // One UID snapshot, fetched in bounded sets. Never combine offset pages.
        for chunk in ids.chunks(128) {
            let mut messages = self.fetch(
                folder,
                chunk,
                "HEADER.FIELDS (Message-ID Date From Subject Content-Type Content-Disposition)",
            )?;
            for id in chunk {
                match messages.remove(id).ok_or_else(service)? {
                    Ok(m) => rows.push(m.envelope),
                    Err(BackendError::Unreadable(_)) if tolerant => skipped += 1,
                    Err(e) => return Err(e),
                }
            }
        }
        rows.sort_by_cached_key(|row| {
            std::cmp::Reverse(chrono::DateTime::parse_from_rfc3339(&row.date).ok())
        });
        Ok((rows, skipped))
    }
    fn large(&mut self, folder: &str, id: u32) -> Result<Result<Message>> {
        let mut headers = self.fetch(folder, &[id], "HEADER")?;
        let mut message = match headers.remove(&id).ok_or_else(service)? {
            Ok(m) => m,
            Err(e) => return Ok(Err(e)),
        };
        let mut parts = Vec::new();
        let mut found = false;
        for attrs in self.uid_rows(id, "BODYSTRUCTURE")? {
            for attr in attrs {
                if let Attr::BodyStructure(body) = attr {
                    if found {
                        return Err(service());
                    }
                    found = true;
                    if let Err(e) =
                        parse::sections(&body, &mut vec![], &mut parts, &mut message.attachments)
                    {
                        return Ok(Err(e));
                    }
                }
            }
        }
        if !found {
            return Err(service());
        }
        message.envelope.has_attachment = !message.attachments.is_empty();
        parts.sort_by_key(|part| part.html);
        for part in parts {
            if part.html && !message.body_text.trim().is_empty() {
                break;
            }
            let path = part
                .path
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(".");
            let mut content = None;
            for attrs in self.uid_rows(id, &format!("BODY.PEEK[{path}]"))? {
                for attr in attrs {
                    if let Attr::BodySection {
                        section: Some(imap_proto::SectionPath::Part(p, None)),
                        index: None,
                        data: Some(data),
                    } = attr
                    {
                        if part.path != p || content.is_some() {
                            return Err(service());
                        }
                        content = Some(data);
                    }
                }
            }
            match part.decode(&content.ok_or_else(service)?) {
                Ok(body) => {
                    if !message.body_text.is_empty() {
                        message.body_text.push('\n')
                    }
                    message.body_text.push_str(&body);
                }
                Err(e) => return Ok(Err(e)),
            }
        }
        Ok(Ok(message))
    }
    fn uid_rows(&mut self, id: u32, items: &str) -> Result<Vec<Vec<Attr<'static>>>> {
        Ok(self
            .command(&format!("UID FETCH {id} (UID {items})"))?
            .into_iter()
            .filter_map(|r| match r {
                Response::Fetch(_, attrs)
                    if attrs.iter().any(|a| matches!(a,Attr::Uid(n) if *n==id)) =>
                {
                    Some(attrs)
                }
                _ => None,
            })
            .collect())
    }
    pub fn batch(
        &mut self,
        folder: &str,
        ids: &[u32],
        headers: bool,
    ) -> Result<Vec<Result<Message>>> {
        let mut unique = ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let mut messages = if headers {
            self.fetch(folder, &unique, "HEADER")?
        } else {
            HashMap::new()
        };
        if !headers {
            let mut sizes = HashMap::new();
            for row in self.command(&format!("UID FETCH {} (UID RFC822.SIZE)", set(&unique)))? {
                if let Response::Fetch(_, attrs) = row {
                    let mut id = None;
                    let mut size = None;
                    for a in attrs {
                        match a {
                            Attr::Uid(n) => id = Some(n),
                            Attr::Rfc822Size(n) => size = Some(n as usize),
                            _ => {}
                        }
                    }
                    if let Some(size) = size {
                        let id = id.filter(|n| unique.contains(n)).ok_or_else(service)?;
                        if sizes.insert(id, size).is_some() {
                            return Err(service());
                        }
                    }
                }
            }
            let mut group = vec![];
            let mut bytes = 0;
            for id in unique {
                let Some(&size) = sizes.get(&id) else {
                    continue;
                };
                if size > parse::MAX_MESSAGE {
                    let message = self.large(folder, id)?;
                    messages.insert(id, message);
                    continue;
                }
                if bytes + size > parse::MAX_MESSAGE {
                    messages.extend(self.fetch(folder, &group, "")?);
                    bytes = 0;
                    group.clear();
                }
                group.push(id);
                bytes += size;
            }
            if !group.is_empty() {
                messages.extend(self.fetch(folder, &group, "")?);
            }
        }
        // Move each message out once. Only duplicate input locations need a copy.
        let mut seen = HashSet::new();
        let mut ordered = Vec::with_capacity(ids.len());
        for id in ids {
            let row = if seen.insert(id) {
                messages.remove(id)
            } else {
                ids.iter()
                    .position(|u| u == id)
                    .and_then(|i| ordered.get(i).cloned())
            };
            ordered.push(
                row.unwrap_or_else(|| Err(BackendError::NotFound("message UID absent".into()))),
            );
        }
        Ok(ordered)
    }
    pub fn append(&mut self, folder: &str, data: &[u8]) -> Result<()> {
        self.request(
            &format!(
                "APPEND {} (\\Draft \\Seen) {{{}}}",
                mailbox(folder)?,
                data.len()
            ),
            Some(data),
        )?;
        Ok(())
    }
    pub fn move_ids(&mut self, ids: &[u32], to: &str) -> Result<()> {
        if !self
            .folders()?
            .iter()
            .any(|n| n == to || (n == INBOX && to.eq_ignore_ascii_case(INBOX)))
        {
            return Err(BackendError::NotFound("destination mailbox absent".into()));
        }
        if self.capabilities.is_none() {
            let caps = self
                .command("CAPABILITY")?
                .into_iter()
                .filter_map(|r| match r {
                    Response::Capabilities(v) => Some(v),
                    _ => None,
                })
                .flatten()
                .filter_map(|c| match c {
                    Capability::Atom(a) => Some(a.to_ascii_uppercase()),
                    _ => None,
                })
                .collect::<HashSet<_>>();
            self.capabilities = Some(caps);
        }
        let caps = self.capabilities.as_ref().unwrap();
        let uids = set(ids);
        let target = mailbox(to)?;
        if caps.contains("MOVE") {
            self.command(&format!("UID MOVE {uids} {target}"))?;
        } else if caps.contains("UIDPLUS") {
            self.command(&format!("UID COPY {uids} {target}"))?;
            self.command(&format!("UID STORE {uids} +FLAGS.SILENT (\\Deleted)"))?;
            self.command(&format!("UID EXPUNGE {uids}"))?;
        } else {
            return Err(BackendError::Service(
                "move requires MOVE or UIDPLUS".into(),
            ));
        }
        Ok(())
    }
}
fn set(ids: &[u32]) -> String {
    ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
}
