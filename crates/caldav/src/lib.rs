//! Synchronous native CalDAV adapter (RFC 4791 + RFC 6578) with lossless iCalendar patching.
pub mod dav;
pub mod event;
mod mutation;
pub mod source;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod time;
pub mod todo;

pub use dav::{
    CollectionState, DavError, DavResponse, DavTransport, HttpTransport, SyncCollection,
};
pub use mutation::{allow_delete, revision as validate_revision, single_with as writable_event};
use roxmltree::Document;
use stagecoach_types::calendar::*;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use url::Url;

/// Unfold RFC 5545 content lines (continuations begin with a space or tab) into one line
/// per logical content line. Used to inspect what a source *says* — component kinds,
/// property names — without changing how its bytes are stored or rewritten.
fn unfold(raw: &str) -> String {
    let mut logical = String::with_capacity(raw.len());
    let mut first = true;
    for line in raw.lines() {
        let continuation = line.starts_with([' ', '\t']);
        if continuation {
            logical.push_str(&line[1..]);
        } else {
            if !first {
                logical.push('\n');
            }
            logical.push_str(line);
        }
        first = false;
    }
    logical
}

#[derive(Debug, Clone)]
pub struct Config {
    /// CalDAV calendar-home-set URL ending in `/`.
    pub home: String,
    /// Private 0600 file with login on line 1 and app password on line 2.
    pub secret_file: PathBuf,
    /// Fallback timezone for date-only all-day events and floating to-do DUE dates.
    pub timezone: String,
    pub timeout: Duration,
}

impl Config {
    pub fn validate(&self) -> Result<(), CalendarError> {
        time::timezone(&self.timezone)?;
        dav::validate_home_url(&self.home)?;
        if self.secret_file.as_os_str().is_empty() || self.timeout.is_zero() {
            return Err(time::invalid(
                "configure CalDAV home URL, secret_file, timezone and positive timeout",
            ));
        }
        Ok(())
    }
}

const READER_WORKERS: usize = 4;
const MULTIGET_CHUNK: usize = 50;

type QueryRow = (String, Option<String>, Option<String>);

#[derive(Clone)]
pub struct CalDavClient<T = HttpTransport> {
    config: Config,
    home: Url,
    transport: T,
    todo_cache: Arc<Mutex<HashMap<String, (CollectionState, Census)>>>,
    written: Arc<Mutex<HashMap<(String, String), String>>>,
}

impl CalDavClient<HttpTransport> {
    pub fn new(config: Config) -> Result<Self, CalendarError> {
        config.validate()?;
        let transport = HttpTransport::new(config.secret_file.clone(), config.timeout);
        Self::with_transport(config, transport)
    }
}

impl<T: DavTransport> CalDavClient<T> {
    pub fn with_transport(config: Config, transport: T) -> Result<Self, CalendarError> {
        config.validate()?;
        let home = dav::validate_home_url(&config.home)?;
        Ok(Self {
            config,
            home,
            transport,
            todo_cache: Default::default(),
            written: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn timezone(&self) -> &str {
        &self.config.timezone
    }

    pub(crate) fn record_written_etag(&self, calendar: &str, id: &str, etag: &str) {
        if let Ok(mut map) = self.written.lock() {
            map.insert(
                (calendar.to_owned(), id.to_owned()),
                dav::normalize_etag(etag),
            );
        }
    }

    pub fn is_written_etag(&self, calendar: &str, id: &str, etag: &str) -> bool {
        let normalized = dav::normalize_etag(etag);
        self.written
            .lock()
            .ok()
            .and_then(|map| map.get(&(calendar.to_owned(), id.to_owned())).cloned())
            .is_some_and(|saved| saved == normalized)
    }

    fn xml_request(
        &self,
        method: &str,
        url: &Url,
        depth: Option<&str>,
        body: &str,
    ) -> Result<DavResponse, DavError> {
        let mut headers = vec![("Content-Type", "application/xml; charset=utf-8")];
        if let Some(d) = depth {
            headers.push(("Depth", d));
        }
        let resp = self
            .transport
            .request(method, url.as_str(), &headers, Some(body))?;
        match resp.status {
            207 => Ok(resp),
            429 => Err(DavError::RateLimited(resp.retry_after.unwrap_or(60))),
            404 => Err(DavError::Calendar(CalendarError::NotFound(
                "calendar collection not found".into(),
            ))),
            403 | 410 if method == "REPORT" => Err(DavError::TokenExpired),
            _ if method == "REPORT" && resp.body.contains("valid-sync-token") => {
                Err(DavError::TokenExpired)
            }
            _ => Err(DavError::Calendar(CalendarError::Service(format!(
                "CalDAV {method} failed with HTTP {}",
                resp.status
            )))),
        }
    }

    fn dav_err(err: DavError) -> CalendarError {
        match err {
            DavError::Calendar(e) => e,
            DavError::RateLimited(_) => {
                CalendarError::Service("CalDAV server rate limited the request".into())
            }
            DavError::TokenExpired => CalendarError::Service("CalDAV sync token expired".into()),
        }
    }

    /// Lightweight `PROPFIND Depth: 0` for `getctag` and `sync-token` (for delta polling).
    pub fn propfind_ctag(&self, calendar: &str) -> Result<CollectionState, DavError> {
        let col = dav::collection_url(&self.home, calendar)?;
        const BODY: &str = r#"<d:propfind xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/"><d:prop><cs:getctag/><d:sync-token/></d:prop></d:propfind>"#;
        let resp = self.xml_request("PROPFIND", &col, Some("0"), BODY)?;
        let doc = Document::parse(&resp.body)
            .map_err(|_| time::invalid("malformed CalDAV PROPFIND XML"))?;
        let root = dav::parse_multistatus(&doc)?;
        Ok(CollectionState {
            ctag: dav::text_of(root, Some(dav::CS_NS), "getctag")
                .or_else(|| dav::text_of(root, None, "getctag")),
            sync_token: dav::text_of(root, Some(dav::DAV_NS), "sync-token"),
        })
    }

    /// RFC 6578 `REPORT sync-collection` (no `Depth` header per §3.2).
    pub fn sync_collection(
        &self,
        calendar: &str,
        sync_token: &str,
    ) -> Result<SyncCollection, DavError> {
        let col = dav::collection_url(&self.home, calendar)?;
        let token = dav::xml_escape(sync_token);
        let body = format!(
            r#"<d:sync-collection xmlns:d="DAV:"><d:sync-token>{token}</d:sync-token><d:sync-level>1</d:sync-level><d:prop><d:getetag/></d:prop></d:sync-collection>"#
        );
        let resp = self.xml_request("REPORT", &col, None, &body)?;
        let doc = Document::parse(&resp.body)
            .map_err(|_| time::invalid("malformed CalDAV sync-collection XML"))?;
        let root = dav::parse_multistatus(&doc)?;
        let next_token = root
            .children()
            .find(|n| n.has_tag_name((dav::DAV_NS, "sync-token")))
            .and_then(|n| n.text())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| time::invalid("sync-collection response missing sync-token"))?
            .to_owned();
        let mut changed = Vec::new();
        let mut deleted = Vec::new();
        for row in root
            .children()
            .filter(|n| n.has_tag_name((dav::DAV_NS, "response")))
        {
            let href = dav::text_of(row, Some(dav::DAV_NS), "href")
                .ok_or_else(|| time::invalid("sync-collection response missing href"))?;
            let Some(id) = dav::member_id(&col, &href)? else {
                continue;
            };
            let status = dav::response_status(row);
            if status == Some("404") {
                deleted.push(id);
                continue;
            }
            if !matches!(status, None | Some("200")) {
                return Err(time::invalid("partial CalDAV sync-collection response").into());
            }
            let etag = dav::text_of(row, Some(dav::DAV_NS), "getetag")
                .ok_or_else(|| time::invalid("sync-collection item missing getetag"))?;
            changed.push((id, dav::normalize_etag(&etag)));
        }
        Ok(SyncCollection {
            sync_token: next_token,
            changed,
            deleted,
        })
    }

    /// RFC 4791 §7.9 `REPORT calendar-multiget` in bounded chunks.
    /// Returns `(id, normalized_etag, raw_ical)` for every found object.
    pub fn multiget(
        &self,
        calendar: &str,
        ids: &[String],
    ) -> Result<Vec<(String, Option<String>, String)>, DavError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let col = dav::collection_url(&self.home, calendar)?;
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(MULTIGET_CHUNK) {
            let mut hrefs = String::new();
            for id in chunk {
                let url = dav::resource_url(&self.home, calendar, id)?;
                hrefs.push_str("<d:href>");
                hrefs.push_str(&dav::xml_escape(url.path()));
                hrefs.push_str("</d:href>");
            }
            let body = format!(
                r#"<c:calendar-multiget xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data/></d:prop>{hrefs}</c:calendar-multiget>"#
            );
            let resp = self.xml_request("REPORT", &col, Some("1"), &body)?;
            let doc = Document::parse(&resp.body)
                .map_err(|_| time::invalid("malformed CalDAV multiget XML"))?;
            let root = dav::parse_multistatus(&doc)?;
            for row in root
                .children()
                .filter(|n| n.has_tag_name((dav::DAV_NS, "response")))
            {
                if dav::response_status(row) == Some("404") {
                    continue;
                }
                let href = dav::text_of(row, Some(dav::DAV_NS), "href")
                    .ok_or_else(|| time::invalid("multiget response missing href"))?;
                let Some(id) = dav::member_id(&col, &href)? else {
                    continue;
                };
                let etag = dav::text_of(row, Some(dav::DAV_NS), "getetag")
                    .map(|t| dav::normalize_etag(&t));
                let Some(raw) = dav::raw_text_of(row, Some(dav::CALDAV_NS), "calendar-data") else {
                    continue;
                };
                out.push((id, etag, raw));
            }
        }
        Ok(out)
    }

    // Only merge a complete delta for the exact token we just observed.
    // A missing or newer multiget row, expired token or partial response
    // falls back to the ordinary full query.
    fn todo_delta(
        &self,
        calendar: &str,
        old: &CollectionState,
        new: &CollectionState,
        mut prior: Census,
    ) -> Option<(Census, Vec<QueryRow>)> {
        let token = old.sync_token.as_deref().filter(|v| !v.is_empty())?;
        let expected = new
            .sync_token
            .as_deref()
            .filter(|v| !v.is_empty() && *v != token)?;
        let delta = self.sync_collection(calendar, token).ok()?;
        if delta.sync_token != expected {
            return None;
        }
        let mut touched: HashSet<_> = delta.deleted.into_iter().collect();
        let mut revisions = HashMap::new();
        for (id, etag) in delta.changed {
            if !touched.insert(id.clone()) {
                return None;
            }
            revisions.insert(id, etag);
        }
        let ids = revisions.keys().cloned().collect::<Vec<_>>();
        let mut rows = vec![];
        for (id, etag, raw) in self.multiget(calendar, &ids).ok()? {
            if revisions.remove(&id)? != *etag.as_ref()? {
                return None;
            }
            rows.push((id, etag, Some(raw)));
        }
        if !revisions.is_empty() {
            return None;
        }
        prior.todos.retain(|todo| !touched.contains(&todo.id));
        prior.unreadable.retain(|id| !touched.contains(id));
        Some((prior, rows))
    }

    fn calendar_query(&self, calendar: &str, body: &str) -> Result<Vec<QueryRow>, CalendarError> {
        let col = dav::collection_url(&self.home, calendar)?;
        let resp = self
            .xml_request("REPORT", &col, Some("1"), body)
            .map_err(Self::dav_err)?;
        let doc = Document::parse(&resp.body)
            .map_err(|_| time::invalid("malformed CalDAV calendar-query XML"))?;
        let root = dav::parse_multistatus(&doc)?;
        let mut rows = Vec::new();
        for row in root
            .children()
            .filter(|n| n.has_tag_name((dav::DAV_NS, "response")))
        {
            if dav::response_status(row) == Some("404") {
                continue;
            }
            let href = dav::text_of(row, Some(dav::DAV_NS), "href")
                .ok_or_else(|| time::invalid("calendar-query response missing href"))?;
            let Some(id) = dav::member_id(&col, &href)? else {
                continue;
            };
            let etag =
                dav::text_of(row, Some(dav::DAV_NS), "getetag").map(|t| dav::normalize_etag(&t));
            let raw = dav::raw_text_of(row, Some(dav::CALDAV_NS), "calendar-data");
            rows.push((id, etag, raw));
        }
        Ok(rows)
    }

    fn read_batch<R: Send>(
        &self,
        calendars: &[&str],
        f: impl Fn(&Self, &str) -> Result<R, CalendarError> + Sync,
    ) -> Vec<Result<R, CalendarError>> {
        if calendars.len() < 2 {
            return calendars.iter().map(|c| f(self, c)).collect();
        }
        let workers = READER_WORKERS.min(calendars.len());
        let chunk_size = calendars.len().div_ceil(workers);
        std::thread::scope(|scope| {
            let handles: Vec<_> = calendars
                .chunks(chunk_size)
                .map(|chunk| {
                    let f = &f;
                    scope.spawn(move || chunk.iter().map(|c| f(self, c)).collect::<Vec<_>>())
                })
                .collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().expect("calendar reader worker panicked"))
                .collect()
        })
    }
}

pub(crate) fn nonempty(value: &str) -> Result<(), CalendarError> {
    if value.trim().is_empty() {
        Err(time::invalid("provide a nonempty calendar or event id"))
    } else {
        Ok(())
    }
}

impl<T: DavTransport> CalendarBackend for CalDavClient<T> {
    fn calendars(&self) -> Result<Vec<Calendar>, CalendarError> {
        const BODY: &str = r#"<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:displayname/><d:resourcetype/><c:supported-calendar-component-set/></d:prop></d:propfind>"#;
        let resp = self
            .xml_request("PROPFIND", &self.home, Some("1"), BODY)
            .map_err(Self::dav_err)?;
        let doc = Document::parse(&resp.body)
            .map_err(|_| time::invalid("malformed CalDAV calendar list XML"))?;
        let root = dav::parse_multistatus(&doc)?;
        let mut calendars = Vec::new();
        let mut ids = HashSet::new();
        for row in root
            .children()
            .filter(|n| n.has_tag_name((dav::DAV_NS, "response")))
        {
            let Some(href) = dav::text_of(row, Some(dav::DAV_NS), "href") else {
                continue;
            };
            let resolved = self
                .home
                .join(&href)
                .map_err(|_| time::invalid("invalid calendar href"))?;
            if resolved.path().trim_end_matches('/') == self.home.path().trim_end_matches('/') {
                continue;
            }
            let Some(rt) = row
                .descendants()
                .find(|n| n.has_tag_name((dav::DAV_NS, "resourcetype")))
            else {
                continue;
            };
            let is_calendar = rt
                .children()
                .any(|n| n.has_tag_name((dav::CALDAV_NS, "calendar")));
            let is_scheduling = rt.children().any(|n| {
                n.has_tag_name((dav::CALDAV_NS, "schedule-inbox"))
                    || n.has_tag_name((dav::CALDAV_NS, "schedule-outbox"))
            });
            if !is_calendar || is_scheduling {
                continue;
            }
            let rel = resolved
                .path()
                .strip_prefix(self.home.path())
                .map(|p| p.trim_end_matches('/'))
                .ok_or_else(|| time::invalid("calendar href escapes home"))?;
            if rel.is_empty() || rel.contains('/') {
                continue;
            }
            let id = rel.to_owned();
            nonempty(&id)?;
            if !ids.insert(id.clone()) {
                return Err(time::invalid(
                    "duplicate calendar identities in CalDAV response",
                ));
            }
            let name =
                dav::text_of(row, Some(dav::DAV_NS), "displayname").unwrap_or_else(|| id.clone());
            let components = row
                .descendants()
                .find(|n| n.has_tag_name((dav::CALDAV_NS, "supported-calendar-component-set")))
                .map(|set| {
                    set.children()
                        .filter(|n| n.has_tag_name((dav::CALDAV_NS, "comp")))
                        .filter_map(|n| n.attribute("name").map(str::to_owned))
                        .collect::<Vec<_>>()
                });
            calendars.push(Calendar {
                id,
                name,
                timezone: Some(self.config.timezone.clone()),
                components,
            });
        }
        if calendars.len() > 100 {
            return Err(time::invalid(
                "too many calendars; narrow the configured account",
            ));
        }
        Ok(calendars)
    }

    fn has_event_uid(&self, calendar: &str, uid: &str) -> Result<bool, CalendarError> {
        use ical::parser::Component as _;
        nonempty(calendar)?;
        nonempty(uid)?;
        let escaped = dav::xml_escape(uid);
        let body = format!(
            r#"<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"><c:prop-filter name="UID"><c:text-match collation="i;octet">{escaped}</c:text-match></c:prop-filter></c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"#
        );
        for (_, _, raw) in self.calendar_query(calendar, &body)? {
            let raw = raw.ok_or_else(|| time::invalid("unreadable calendar item"))?;
            if todo::calendar_object(&raw)?.events.iter().any(|ev| {
                ev.get_property("UID")
                    .and_then(|p| p.value.as_deref())
                    .is_some_and(|v| source::unescape(v) == uid)
            }) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn event_uids(&self, calendar: &str) -> Result<HashSet<String>, CalendarError> {
        use ical::parser::Component as _;
        nonempty(calendar)?;
        const BODY: &str = r#"<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><c:calendar-data><c:comp name="VCALENDAR"><c:comp name="VEVENT"><c:prop name="UID"/></c:comp></c:comp></c:calendar-data></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"/></c:comp-filter></c:filter></c:calendar-query>"#;
        let mut uids = HashSet::new();
        for (_, _, raw) in self.calendar_query(calendar, BODY)? {
            let raw = raw.ok_or_else(|| time::invalid("unreadable calendar item"))?;
            for ev in todo::calendar_object(&raw)?.events {
                if let Some(value) = ev.get_property("UID").and_then(|p| p.value.as_deref()) {
                    uids.insert(source::unescape(value));
                }
            }
        }
        Ok(uids)
    }

    fn events(&self, calendar: &str, from: &str, to: &str) -> Result<Vec<Event>, CalendarError> {
        nonempty(calendar)?;
        let (from_time, to_time) = time::range(from, to)?;
        // Widen query bounds by 1 day on each side so all-day events in local zones
        // are never missed by UTC comparison, then filter locally by exact bounds.
        let q_from = (from_time.with_timezone(&chrono::Utc) - chrono::Duration::days(1))
            .format("%Y%m%dT%H%M%SZ");
        let q_to = (to_time.with_timezone(&chrono::Utc) + chrono::Duration::days(1))
            .format("%Y%m%dT%H%M%SZ");
        let body = format!(
            r#"<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data><c:expand start="{q_from}" end="{q_to}"/></c:calendar-data></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"><c:time-range start="{q_from}" end="{q_to}"/></c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"#
        );
        let rows = self.calendar_query(calendar, &body)?;
        let mut seen = HashSet::new();
        // Bounds are computed once per event here and reused for the ordering.
        let mut events: Vec<(chrono::DateTime<chrono::FixedOffset>, Event)> = Vec::new();
        for (id, etag, raw) in rows {
            let raw = raw.ok_or_else(|| time::invalid("calendar event missing iCalendar data"))?;
            for ev in event::vevents(&raw, calendar, &id, etag, &self.config.timezone, false)? {
                if !seen.insert((ev.id.clone(), ev.uid.clone(), ev.recurrence_id.clone())) {
                    return Err(time::invalid(
                        "duplicate or recurring event identities require occurrence expansion",
                    ));
                }
                let (start, end) = time::event_bounds(&ev, Some(&self.config.timezone))?;
                if start < to_time && end > from_time {
                    events.push((start, ev));
                }
            }
        }
        if events.len() > 1000 {
            return Err(time::invalid("too many events; narrow the requested range"));
        }
        events.sort_by_key(|(start, _)| *start);
        Ok(events.into_iter().map(|(_, ev)| ev).collect())
    }

    fn events_batch(
        &self,
        calendars: &[&str],
        from: &str,
        to: &str,
    ) -> Vec<Result<Vec<Event>, CalendarError>> {
        self.read_batch(calendars, |b, cal| b.events(cal, from, to))
    }

    fn get(&self, calendar: &str, id: &str) -> Result<Event, CalendarError> {
        let object = self.get_object(calendar, id)?;
        if object.events.len() != 1 {
            return Err(time::invalid(
                "multiple components; use calendar.object to read the full series",
            ));
        }
        Ok(object.events.into_iter().next().unwrap())
    }

    fn get_object(&self, calendar: &str, id: &str) -> Result<CalendarObject, CalendarError> {
        nonempty(calendar)?;
        nonempty(id)?;
        let url = dav::resource_url(&self.home, calendar, id)?;
        let resp = self.transport.request("GET", url.as_str(), &[], None)?;
        match resp.status {
            200 => {}
            404 => {
                return Err(CalendarError::NotFound(
                    "server object is absent; refresh the calendar".into(),
                ))
            }
            status => {
                return Err(CalendarError::Service(format!(
                    "CalDAV GET failed with HTTP {status}"
                )))
            }
        }
        let revision = resp.etag;
        let raw = resp.body;
        // One parse serves the component checks and the typed projection alike.
        let parsed_cal = todo::calendar_object(&raw)?;
        if !parsed_cal.journals.is_empty()
            || (!parsed_cal.todos.is_empty() && !parsed_cal.events.is_empty())
        {
            return Err(time::invalid(
                "object mixes components; only VEVENT and VTODO are understood",
            ));
        }
        let zone = self.config.timezone.as_str();
        if !parsed_cal.todos.is_empty() {
            let parsed = todo::Parsed::from(parsed_cal);
            let mut master = todo::todo_parsed(&parsed, &raw, calendar, id, Some(zone))?;
            master.revision = revision.clone();
            let mut overrides = todo::overrides_parsed(&parsed, calendar, Some(zone))?;
            for item in &mut overrides {
                item.revision = revision.clone();
            }
            let mut events = vec![master];
            events.append(&mut overrides);
            return Ok(CalendarObject {
                id: id.into(),
                calendar: calendar.into(),
                revision,
                events,
                source: Some(raw),
            });
        }
        if !parsed_cal.events.is_empty() {
            let events = event::vevents_parsed(
                &parsed_cal,
                &raw,
                calendar,
                id,
                revision.clone(),
                zone,
                true,
            )?;
            return Ok(CalendarObject {
                id: id.into(),
                calendar: calendar.into(),
                revision,
                events,
                source: Some(raw),
            });
        }
        Err(time::invalid("calendar object holds no VEVENT or VTODO"))
    }

    fn todos(&self, calendar: &str) -> Result<Census, CalendarError> {
        nonempty(calendar)?;
        const BODY: &str = r#"<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VTODO"/></c:comp-filter></c:filter></c:calendar-query>"#;
        // Sample before REPORT so a concurrent edit cannot label stale rows with a newer token.
        let state = self.propfind_ctag(calendar).ok().filter(|s| {
            [&s.ctag, &s.sync_token]
                .into_iter()
                .flatten()
                .any(|v| !v.trim().is_empty())
        });
        let cached = self
            .todo_cache
            .lock()
            .ok()
            .and_then(|cache| cache.get(calendar).cloned());
        let delta = match (cached, state.as_ref()) {
            (Some((old, census)), Some(new)) if &old == new => return Ok(census),
            (Some((old, census)), Some(new)) => self.todo_delta(calendar, &old, new, census),
            _ => None,
        };
        let (
            Census {
                mut todos,
                mut unreadable,
            },
            items,
        ) = match delta {
            Some(merged) => merged,
            None => (Census::default(), self.calendar_query(calendar, BODY)?),
        };
        for (id, etag, raw) in items {
            let Some(raw) = raw else {
                unreadable.push(id);
                continue;
            };
            // One parse decides what the object is and reads the to-do.
            let Ok(object) = todo::calendar_object(&raw) else {
                unreadable.push(id);
                continue;
            };
            if todo::is_known_non_todo(&object) {
                continue;
            }
            match todo::todo_parsed(
                &object.into(),
                &raw,
                calendar,
                &id,
                Some(self.config.timezone.as_str()),
            ) {
                Ok(mut todo) => {
                    todo.revision = etag;
                    todos.push(todo);
                }
                Err(_) => unreadable.push(id),
            }
        }
        todos.sort_by(|a, b| a.uid.cmp(&b.uid));
        let census = Census { todos, unreadable };
        if let Ok(mut cache) = self.todo_cache.lock() {
            if let Some(state) = state {
                cache.insert(calendar.into(), (state, census.clone()));
            } else {
                cache.remove(calendar);
            }
        }
        Ok(census)
    }

    fn todos_batch(&self, calendars: &[&str]) -> Vec<Result<Census, CalendarError>> {
        self.read_batch(calendars, |b, cal| b.todos(cal))
    }

    fn create(&self, event: &Event, confirmed: bool) -> Result<CalendarMutation, CalendarError> {
        self.mutate_with(event, None, false, confirmed)
    }

    fn update(
        &self,
        event: &Event,
        revision: &str,
        confirmed: bool,
    ) -> Result<CalendarMutation, CalendarError> {
        self.mutate_with(event, Some(revision), false, confirmed)
    }

    fn delete(
        &self,
        calendar: &str,
        id: &str,
        revision: &str,
        confirmed: bool,
    ) -> Result<CalendarMutation, CalendarError> {
        let event = self.checked_current_with(calendar, id, revision, confirmed)?;
        self.mutate_with(&event, Some(revision), true, confirmed)
    }

    fn free_busy(&self, from: &str, to: &str) -> Result<Vec<BusyInterval>, CalendarError> {
        time::range(from, to)?;
        let calendars: Vec<_> = self
            .calendars()?
            .into_iter()
            .filter(|calendar| calendar.accepts(Component::Event))
            .collect();
        let ids: Vec<_> = calendars.iter().map(|c| c.id.as_str()).collect();
        let mut busy = Vec::new();
        for (calendar, rows) in calendars.iter().zip(self.events_batch(&ids, from, to)) {
            busy.extend(time::busy_events(
                &rows?,
                calendar.timezone.as_deref(),
                from,
                to,
            )?);
        }
        time::merge_busy(&busy, from, to)
    }
}
