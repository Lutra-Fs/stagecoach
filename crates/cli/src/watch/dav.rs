use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use roxmltree::{Document, Node};
use stagecoach_types::calendar::CalendarError;
use std::{collections::BTreeMap, sync::Mutex};
use url::Url;

#[derive(Clone, Default, Serialize, Deserialize)]
struct Resource {
    uid: String,
    etag: String,
    last_written_etag: Option<String>,
}
#[derive(Clone, Default, Serialize, Deserialize)]
struct Cursor {
    ctag: Option<String>,
    sync_token: String,
    items: BTreeMap<String, Resource>,
}

#[derive(Clone)]
pub(crate) struct CalDavFeeder {
    cfg: Arc<Config>,
    agent: ureq::Agent,
    // Only allow PUT to a URL learned from a validated collection response.
    known: Arc<Mutex<BTreeMap<String, Cursor>>>,
}
const PROPS: &str = r#"<propfind xmlns="DAV:" xmlns:c="http://calendarserver.org/ns/"><prop><c:getctag/><sync-token/></prop></propfind>"#;
fn value(n: Node<'_, '_>, name: &str) -> Option<String> {
    n.descendants()
        .find(|x| x.has_tag_name(name))?
        .text()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}
fn member(base: &Url, href: &str) -> Result<Url> {
    let u = base.join(href)?;
    ensure!(
        u.origin() == base.origin()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && u.path()
                .strip_prefix(base.path())
                .is_some_and(|p| !p.is_empty()
                    && !p.contains('/')
                    && !p.to_ascii_lowercase().contains("%2f")),
        "invalid member"
    );
    Ok(u)
}
#[derive(Debug)]
struct Retry(u64);
impl std::fmt::Display for Retry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "rate limited")
    }
}
impl std::error::Error for Retry {}

fn retry(r: &ureq::Response) -> anyhow::Error {
    Retry(
        r.header("Retry-After")
            .and_then(|s| s.parse().ok())
            .unwrap_or(60),
    )
    .into()
}

impl CalDavFeeder {
    pub fn new(cfg: Arc<Config>) -> Result<Self> {
        let d = cfg.caldav.as_ref().context("missing caldav")?;
        secret(&d.secret_file)?;
        ensure!(!d.collections.is_empty(), "empty collections");
        for url in d.collections.values() {
            let u = Url::parse(url)?;
            ensure!(
                u.scheme() == "https"
                    && u.username().is_empty()
                    && u.password().is_none()
                    && u.query().is_none()
                    && u.fragment().is_none()
                    && u.path().ends_with('/'),
                "expected HTTPS collection URL ending in /"
            );
        }
        Ok(Self {
            cfg,
            agent: ureq::AgentBuilder::new()
                .redirects(0)
                .timeout(Duration::from_secs(25))
                .build(),
            known: Default::default(),
        })
    }
    fn request(&self, method: &str, url: &Url) -> Result<ureq::Request> {
        let (user, password) = secret(&self.cfg.caldav.as_ref().unwrap().secret_file)?;
        Ok(self.agent.request(method, url.as_str()).set(
            "Authorization",
            &format!("Basic {}", STANDARD.encode(format!("{user}:{password}"))),
        ))
    }
    fn xml(&self, method: &str, url: &Url, body: &str) -> Result<Option<String>> {
        let mut req = self.request(method, url)?;
        if method == "PROPFIND" {
            req = req.set("Depth", "0");
        }
        match req
            .set("Content-Type", "application/xml; charset=utf-8")
            .send_string(body)
        {
            Ok(r) if r.status() == 207 => Ok(Some(r.into_string()?)),
            Err(ureq::Error::Status(429, r)) => Err(retry(&r)),
            Err(ureq::Error::Status(403 | 410, _)) if method == "REPORT" => Ok(None),
            Err(ureq::Error::Status(_, r)) if method == "REPORT" => {
                ensure!(
                    r.into_string()?.contains("valid-sync-token"),
                    "report failed"
                );
                Ok(None)
            }
            _ => anyhow::bail!("DAV request failed"),
        }
    }
    fn poll(
        &self,
        list: &str,
        base: &Url,
        store: &dyn Store,
        old: &Cursor,
    ) -> Result<Option<(Cursor, Vec<DomainEvent>)>> {
        let props = self.xml("PROPFIND", base, PROPS)?.context("PROPFIND")?;
        let root = Document::parse(&props)?;
        let ctag = value(root.root(), "getctag");
        let token = value(root.root(), "sync-token");
        if !old.sync_token.is_empty()
            && (ctag.is_some() || token.is_some())
            && ctag == old.ctag
            && token.as_ref().is_none_or(|s| s == &old.sync_token)
        {
            return Ok(None);
        }
        // Snapshot only on a changed collection. Do not hold the database or
        // operation lock while waiting on the remote server.
        let prior: BTreeMap<_, _> = store
            .matters()?
            .into_iter()
            .filter(|r| r.calendar == list)
            .filter_map(|r| r.cache.todo.map(|e| (e.uid, e.revision)))
            .collect();
        let report = |t: &str| {
            let token = t
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            self.xml("REPORT",base,&format!(r#"<sync-collection xmlns="DAV:"><sync-token>{token}</sync-token><sync-level>1</sync-level><prop><getetag/></prop></sync-collection>"#))
        };
        let mut full = old.sync_token.is_empty();
        let xml = match report(&old.sync_token)? {
            Some(x) => x,
            None if !full => {
                full = true;
                report("")?.context("resync")?
            }
            None => anyhow::bail!("cannot start sync"),
        };
        let doc = Document::parse(&xml)?;
        let root = doc.root_element();
        ensure!(
            root.has_tag_name(("DAV:", "multistatus")),
            "invalid multistatus"
        );
        let sync_token = root
            .children()
            .find(|n| n.has_tag_name(("DAV:", "sync-token")))
            .and_then(|n| n.text())
            .filter(|s| !s.is_empty())
            .context("missing token")?
            .to_owned();
        let mut next = Cursor {
            ctag,
            sync_token,
            items: if full {
                BTreeMap::new()
            } else {
                old.items.clone()
            },
        };
        let mut events = vec![];
        for row in root
            .children()
            .filter(|n| n.has_tag_name(("DAV:", "response")))
        {
            let href = value(row, "href").context("missing href")?;
            let url = member(base, &href)?;
            let key = url.as_str();
            let status = row
                .children()
                .find(|n| n.has_tag_name("status"))
                .and_then(|n| n.text())
                .and_then(|s| s.split_whitespace().nth(1));
            if status == Some("404") {
                next.items.remove(key);
                continue;
            }
            ensure!(matches!(status, None | Some("200")), "partial DAV report");
            let etag = value(row, "getetag").context("missing tag")?;
            if let Some(item) = old
                .items
                .get(key)
                .filter(|i| i.etag == etag || i.last_written_etag.as_ref() == Some(&etag))
            {
                next.items.insert(
                    key.into(),
                    Resource {
                        etag,
                        ..item.clone()
                    },
                );
                continue;
            }
            let r = match self.request("GET", &url)?.set("If-Match", &etag).call() {
                Err(ureq::Error::Status(429, r)) => return Err(retry(&r)),
                result => result?,
            };
            ensure!(
                r.status() == 200 && r.header("ETag").is_none_or(|t| t == etag),
                "changed during GET"
            );
            let raw = r.into_string()?;
            let mut todo = stagecoach_calendula::todo::todo(
                &raw,
                list,
                key,
                Some(&self.cfg.calendar.as_ref().unwrap().timezone),
            )?;
            todo.source = Some(raw);
            todo.revision = Some(etag.clone());
            next.items.insert(
                key.into(),
                Resource {
                    uid: todo.uid.clone(),
                    etag,
                    last_written_etag: None,
                },
            );
            let revision = prior.get(&todo.uid).cloned().flatten();
            events.push(if todo.status.as_deref() == Some("COMPLETED") {
                DomainEvent::TodoCompletedOnPhone(Box::new(todo), revision)
            } else {
                DomainEvent::TodoEditedOnPhone(Box::new(todo), revision)
            });
        }
        for (key, item) in &old.items {
            if !next.items.contains_key(key) {
                events.push(DomainEvent::TodoDeletedOnPhone(item.uid.clone()))
            }
        }
        Ok(Some((next, events)))
    }
    pub(super) async fn run(self, list: String, url: String, core: Arc<Core>, tx: Sender) {
        let key = format!("watch.dav.{list}.{url}");
        let base = Url::parse(&url).unwrap();
        let mut delay = 15;
        loop {
            let (this, c, k, l, b) = (
                self.clone(),
                core.clone(),
                key.clone(),
                list.clone(),
                base.clone(),
            );
            let result = tokio::task::spawn_blocking(move || -> Result<_> {
                let old = {
                    let mut known = this.known.lock().unwrap();
                    match known.entry(l.clone()) {
                        std::collections::btree_map::Entry::Occupied(e) => e.get().clone(),
                        std::collections::btree_map::Entry::Vacant(e) => {
                            e.insert(load(c.store(), &k)?).clone()
                        }
                    }
                };
                this.poll(&l, &b, c.store(), &old)
            })
            .await;
            match result {
                Ok(Ok(Some((mut next, events)))) => {
                    let mut success = true;
                    for event in events {
                        if emit(&tx, event).await.is_err() {
                            success = false;
                            break;
                        }
                    }
                    if success {
                        let mut known = self.known.lock().unwrap();
                        if let Some(prev) = known.get(&list) {
                            for (href, item) in &mut next.items {
                                item.last_written_etag = prev
                                    .items
                                    .get(href)
                                    .filter(|i| {
                                        i.etag == item.etag
                                            || i.last_written_etag.as_ref() == Some(&item.etag)
                                    })
                                    .and_then(|i| i.last_written_etag.clone());
                            }
                        }
                        if save(core.store(), &key, &next).is_ok() {
                            known.insert(list.clone(), next);
                        }
                    }
                    delay = 15;
                }
                Ok(Ok(None)) => delay = (delay + 5).min(30),
                failure => {
                    eprintln!("watch: CalDAV unavailable, retrying");
                    delay = match failure {
                        Ok(Err(e)) => e.downcast_ref::<Retry>().map(|r| r.0.clamp(15, 86400)),
                        _ => None,
                    }
                    .unwrap_or((delay * 2).min(600));
                }
            }
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
    }
}

impl stagecoach_calendula::TodoPut for CalDavFeeder {
    fn put(&self, event: &Event, expected: &str, raw: &str) -> Option<Result<(), CalendarError>> {
        let href = {
            let known = self.known.lock().ok()?;
            let mut matches = known
                .get(&event.calendar)?
                .items
                .iter()
                .filter(|(_, i)| i.uid == event.uid && i.etag == expected);
            let href = matches.next()?.0.clone();
            if matches.next().is_some() {
                return None;
            }
            href
        };
        let base = Url::parse(self.cfg.caldav.as_ref()?.collections.get(&event.calendar)?).ok()?;
        let url = member(&base, &href).ok()?;
        let req = self.request("PUT", &url).ok()?;
        Some(
            match req
                .set("Content-Type", "text/calendar; charset=utf-8")
                .set("If-Match", expected)
                .send_string(raw)
            {
                Ok(r) if (200..300).contains(&r.status()) => {
                    if let Some(item) = self
                        .known
                        .lock()
                        .unwrap()
                        .get_mut(&event.calendar)
                        .and_then(|c| c.items.get_mut(&href))
                    {
                        item.last_written_etag = r.header("ETag").map(str::to_owned);
                    }
                    Ok(())
                }
                Err(ureq::Error::Status(412, _)) => {
                    Err(CalendarError::Conflict("stale DAV revision".into()))
                }
                _ => Err(CalendarError::Service("DAV PUT failed".into())),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::tests::{config, credentials, ICS};
    use stagecoach_calendula::TodoPut;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };
    #[test]
    fn report_expiry_delta_echo_and_deletion() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = Url::parse(&format!("http://{}/list/", listener.local_addr().unwrap())).unwrap();
        assert!(member(&base, "https://elsewhere.example/a.ics").is_err());
        assert!(member(&base, "../a.ics").is_err());
        let server = std::thread::spawn(move || {
            let props = |n| {
                format!(
                    r#"<multistatus xmlns="DAV:"><response><getctag>{n}</getctag><sync-token>t{n}</sync-token></response></multistatus>"#
                )
            };
            let report = |n, status: &str| {
                format!(
                    r#"<multistatus xmlns="DAV:"><response><href>/list/x.ics</href>{status}</response><sync-token>t{n}</sync-token></multistatus>"#
                )
            };
            for (verb, check, status, body) in [
                ("PROPFIND", "depth: 0", 207, props(1)),
                ("REPORT", "<sync-token>stale", 403, String::new()),
                (
                    "REPORT",
                    "<sync-token></sync-token>",
                    207,
                    report(
                        1,
                        "<propstat><prop><getetag>\"one\"</getetag></prop></propstat>",
                    ),
                ),
                ("GET", "if-match: \"one\"", 200, ICS.into()),
                ("PROPFIND", "depth: 0", 207, props(1)),
                ("PUT", "if-match: \"one\"", 204, String::new()),
                ("PROPFIND", "depth: 0", 207, props(2)),
                (
                    "REPORT",
                    "<sync-token>t1",
                    207,
                    report(2, "<getetag>\"two\"</getetag>"),
                ),
                ("PROPFIND", "depth: 0", 207, props(3)),
                (
                    "REPORT",
                    "<sync-token>t2",
                    207,
                    report(3, "<status>HTTP/1.1 404 Not Found</status>"),
                ),
                ("PROPFIND", "depth: 0", 429, String::new()),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&stream);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut headers).unwrap() > 0)
                }
                assert!(headers.starts_with(verb));
                let lower = headers.to_ascii_lowercase();
                let size = lower
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .unwrap_or("0")
                    .parse()
                    .unwrap();
                let mut buf = vec![0; size];
                reader.read_exact(&mut buf).unwrap();
                assert!(lower.contains(check) || String::from_utf8(buf).unwrap().contains(check));
                let tag = if verb == "PUT" {
                    "ETag: \"two\"\r\n"
                } else {
                    ""
                };
                write!(stream,"HTTP/1.1 {status} Test\r\n{tag}Retry-After: 99\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let file = credentials();
        let mut cfg = config();
        cfg.caldav = Some(crate::config::CalDav {
            secret_file: file.path().into(),
            collections: BTreeMap::from([("Tasks".into(), base.to_string())]),
        });
        let client = CalDavFeeder {
            cfg: Arc::new(cfg),
            agent: ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(3))
                .build(),
            known: Default::default(),
        };
        let store = stagecoach_store::SqliteStore::in_memory().unwrap();
        let old = Cursor {
            sync_token: "stale".into(),
            ..Default::default()
        };
        let (first, events) = client.poll("Tasks", &base, &store, &old).unwrap().unwrap();
        let [DomainEvent::TodoCompletedOnPhone(todo, _)] = events.as_slice() else {
            panic!()
        };
        assert!(client
            .poll("Tasks", &base, &store, &first)
            .unwrap()
            .is_none());
        client.known.lock().unwrap().insert("Tasks".into(), first);
        client.put(todo, "\"one\"", ICS).unwrap().unwrap();
        let (second, events) = client
            .poll(
                "Tasks",
                &base,
                &store,
                &client.known.lock().unwrap()["Tasks"],
            )
            .unwrap()
            .unwrap();
        assert!(events.is_empty());
        let (third, events) = client
            .poll("Tasks", &base, &store, &second)
            .unwrap()
            .unwrap();
        assert!(matches!(&events[..],[DomainEvent::TodoDeletedOnPhone(uid)] if uid=="test-task"));
        assert!(third.items.is_empty());
        assert_eq!(
            client
                .poll("Tasks", &base, &store, &third)
                .err()
                .unwrap()
                .downcast_ref::<Retry>()
                .unwrap()
                .0,
            99
        );
        server.join().unwrap();
    }
}
