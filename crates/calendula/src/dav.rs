//! Native synchronous CalDAV HTTP/XML transport (RFC 4791 + RFC 6578).
use crate::time;
use base64::{engine::general_purpose::STANDARD, Engine};
use roxmltree::{Document, Node};
use stagecoach_types::calendar::CalendarError;
use std::{
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;

pub const DAV_NS: &str = "DAV:";
pub const CALDAV_NS: &str = "urn:ietf:params:xml:ns:caldav";
pub const CS_NS: &str = "http://calendarserver.org/ns/";

#[derive(Debug, Clone)]
pub struct DavResponse {
    pub status: u16,
    pub etag: Option<String>,
    pub retry_after: Option<u64>,
    pub body: String,
}

#[derive(Debug)]
pub enum DavError {
    RateLimited(u64),
    TokenExpired,
    Calendar(CalendarError),
}

impl From<CalendarError> for DavError {
    fn from(error: CalendarError) -> Self {
        Self::Calendar(error)
    }
}

pub trait DavTransport: Send + Sync {
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Result<DavResponse, CalendarError>;
}

#[derive(Clone)]
pub struct HttpTransport {
    agent: ureq::Agent,
    secret_file: PathBuf,
}

impl HttpTransport {
    pub fn new(secret_file: PathBuf, timeout: Duration) -> Self {
        Self {
            agent: ureq::AgentBuilder::new()
                .redirects(0)
                .timeout(timeout)
                .build(),
            secret_file,
        }
    }
}

/// Read a private 0600 regular file (never following symlinks) containing
/// two LF-terminated lines: account login and app password.
pub fn read_secret(path: &Path) -> Result<(String, String), CalendarError> {
    let bad = || CalendarError::Service("invalid CalDAV secret file".into());
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| bad())?;
    let meta = file.metadata().map_err(|_| bad())?;
    if !meta.is_file() || meta.mode() & 0o7777 != 0o600 || meta.len() > 8192 {
        return Err(bad());
    }
    let mut text = String::new();
    file.take(8193)
        .read_to_string(&mut text)
        .map_err(|_| bad())?;
    if text.contains(['\0', '\r']) {
        return Err(bad());
    }
    let mut lines = text.lines();
    let user = lines.next().ok_or_else(bad)?;
    let pass = lines.next().ok_or_else(bad)?;
    if user.is_empty() || pass.is_empty() || lines.next().is_some() || user.contains(':') {
        return Err(bad());
    }
    Ok((user.into(), pass.into()))
}

impl DavTransport for HttpTransport {
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Result<DavResponse, CalendarError> {
        let (user, password) = read_secret(&self.secret_file)?;
        let mut req = self.agent.request(method, url).set(
            "Authorization",
            &format!("Basic {}", STANDARD.encode(format!("{user}:{password}"))),
        );
        for &(k, v) in headers {
            req = req.set(k, v);
        }
        let result = match body {
            Some(text) => req.send_string(text),
            None => req.call(),
        };
        let response = match result {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(_) => {
                return Err(CalendarError::Service(
                    "CalDAV request failed; check network, credentials and timeout".into(),
                ))
            }
        };
        let status = response.status();
        let etag = response.header("ETag").map(normalize_etag);
        let retry_after = response
            .header("Retry-After")
            .and_then(|s| s.trim().parse().ok());
        let body = response
            .into_string()
            .map_err(|_| CalendarError::Service("failed reading CalDAV response body".into()))?;
        Ok(DavResponse {
            status,
            etag,
            retry_after,
            body,
        })
    }
}

/// Strip outer HTTP quotes from strong ETags so stored revisions stay canonical
/// across CalDAV responses and existing SQLite rows.
pub fn normalize_etag(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        Some(inner) => inner.to_owned(),
        None => trimmed.to_owned(),
    }
}

/// Quote a validated strong ETag for `If-Match`.
pub fn quoted_etag(raw: &str) -> String {
    format!("\"{}\"", normalize_etag(raw))
}

pub fn validate_home_url(raw: &str) -> Result<Url, CalendarError> {
    let url = Url::parse(raw)
        .map_err(|_| time::invalid("configure a valid CalDAV home URL ending in /"))?;
    let loopback = matches!(
        url.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
    );
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    if !scheme_ok
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.path().ends_with('/')
    {
        return Err(time::invalid(
            "configure an HTTPS CalDAV home URL ending in / (HTTP allowed on loopback only)",
        ));
    }
    Ok(url)
}

fn safe_segment(value: &str) -> Result<(), CalendarError> {
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.contains(['/', '\\', '?', '#', '\r', '\n', '\0'])
        || value.to_ascii_lowercase().contains("%2f")
    {
        return Err(time::invalid("unsafe CalDAV path segment"));
    }
    Ok(())
}

pub fn collection_url(home: &Url, calendar: &str) -> Result<Url, CalendarError> {
    safe_segment(calendar)?;
    let url = home
        .join(&format!("{calendar}/"))
        .map_err(|_| time::invalid("invalid calendar path"))?;
    if url.origin() != home.origin() || !url.path().starts_with(home.path()) {
        return Err(time::invalid("calendar URL escapes CalDAV home"));
    }
    Ok(url)
}

pub fn resource_url(home: &Url, calendar: &str, id: &str) -> Result<Url, CalendarError> {
    safe_segment(id)?;
    let col = collection_url(home, calendar)?;
    let url = col
        .join(id)
        .map_err(|_| time::invalid("invalid calendar object id"))?;
    if url.origin() != col.origin()
        || url.path().strip_prefix(col.path()).is_none_or(|p| {
            p.is_empty() || p.contains('/') || p.to_ascii_lowercase().contains("%2f")
        })
    {
        return Err(time::invalid("object URL escapes calendar collection"));
    }
    Ok(url)
}

/// Resolve a `<D:href>` returned in a collection multistatus into its direct child
/// filename segment (`id`), rejecting anything outside the collection.
pub fn member_id(collection: &Url, href: &str) -> Result<Option<String>, CalendarError> {
    let resolved = collection
        .join(href)
        .map_err(|_| time::invalid("invalid DAV href"))?;
    if resolved.origin() != collection.origin()
        || !resolved.username().is_empty()
        || resolved.password().is_some()
        || resolved.query().is_some()
        || resolved.fragment().is_some()
    {
        return Err(time::invalid("DAV href escapes collection origin"));
    }
    if resolved.path() == collection.path() {
        return Ok(None);
    }
    let rel = resolved
        .path()
        .strip_prefix(collection.path())
        .ok_or_else(|| time::invalid("DAV href escapes collection"))?;
    if rel.is_empty() || rel.contains('/') || rel.to_ascii_lowercase().contains("%2f") {
        return Err(time::invalid("DAV href is not a direct collection member"));
    }
    Ok(Some(rel.to_owned()))
}

pub fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn text_of(node: Node<'_, '_>, ns: Option<&str>, name: &str) -> Option<String> {
    node.descendants()
        .find(|n| match ns {
            Some(ns) => n.has_tag_name((ns, name)),
            None => n.has_tag_name(name),
        })?
        .text()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn raw_text_of(node: Node<'_, '_>, ns: Option<&str>, name: &str) -> Option<String> {
    node.descendants()
        .find(|n| match ns {
            Some(ns) => n.has_tag_name((ns, name)),
            None => n.has_tag_name(name),
        })?
        .text()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn parse_multistatus<'a>(doc: &'a Document<'a>) -> Result<Node<'a, 'a>, CalendarError> {
    let root = doc.root_element();
    if !root.has_tag_name((DAV_NS, "multistatus")) {
        return Err(time::invalid(
            "unexpected CalDAV response (not multistatus)",
        ));
    }
    Ok(root)
}

pub fn response_status<'a>(row: Node<'a, 'a>) -> Option<&'a str> {
    row.children()
        .find(|n| n.has_tag_name((DAV_NS, "status")))
        .and_then(|n| n.text())
        .and_then(|s| s.split_whitespace().nth(1))
}

#[derive(Debug, Clone)]
pub struct CollectionState {
    pub ctag: Option<String>,
    pub sync_token: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SyncCollection {
    pub sync_token: String,
    pub changed: Vec<(String, String)>,
    pub deleted: Vec<String>,
}

/// Deterministic filename for a newly created CalDAV resource from its UID.
pub fn resource_id_for_uid(uid: &str) -> String {
    let clean: String = uid
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('.');
    if trimmed.is_empty() {
        "stagecoach-item.ics".into()
    } else if trimmed.ends_with(".ics") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.ics")
    }
}
