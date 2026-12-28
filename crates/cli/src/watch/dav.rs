//! Delta CalDAV polling using the shared native `stagecoach_caldav::CalDavClient`.
use super::*;
use stagecoach_caldav::{CalDavClient, DavError, DavTransport};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Default, Serialize, Deserialize)]
struct Resource {
    uid: String,
    etag: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Cursor {
    ctag: Option<String>,
    sync_token: String,
    items: BTreeMap<String, Resource>,
}

/// Every distinct VTODO list watched by CalDAV (from `[calendar]` + `[matters]`).
pub(super) fn watched_lists(cfg: &Config) -> Vec<String> {
    let mut lists = BTreeSet::new();
    if let Some(c) = &cfg.calendar {
        if let Some(t) = &c.todo_list {
            lists.insert(t.clone());
        }
        if let Some(w) = &c.waiting_list {
            lists.insert(w.clone());
        }
    }
    for name in cfg.matters.groups.action_lists.iter().flatten() {
        lists.insert(name.clone());
    }
    for name in cfg.matters.groups.waiting_lists.iter().flatten() {
        lists.insert(name.clone());
    }
    lists.into_iter().collect()
}

fn poll<T: DavTransport>(
    client: &CalDavClient<T>,
    list: &str,
    store: &dyn Store,
    old: &Cursor,
) -> std::result::Result<Option<(Cursor, Vec<DomainEvent>)>, DavError> {
    let state = client.propfind_ctag(list)?;
    if !old.sync_token.is_empty()
        && (state.ctag.is_some() || state.sync_token.is_some())
        && state.ctag == old.ctag
        && state
            .sync_token
            .as_deref()
            .is_none_or(|s| s == old.sync_token)
    {
        return Ok(None);
    }

    // Snapshot stored revisions before calling the remote server so we never hold
    // the DB or operation lock during network I/O.
    let mut prior_by_uid: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut prior_by_id: BTreeMap<String, (String, String)> = BTreeMap::new();
    for r in store.matters().map_err(|_| {
        stagecoach_types::calendar::CalendarError::Service("store read failed".into())
    })? {
        if r.calendar == list {
            if let Some(todo) = r.cache.todo {
                if let Some(rev) = todo.revision.clone() {
                    prior_by_id.insert(todo.id.clone(), (todo.uid.clone(), rev));
                }
                prior_by_uid.insert(todo.uid, todo.revision);
            }
        }
    }

    let mut full = old.sync_token.is_empty();
    let delta = match client.sync_collection(list, &old.sync_token) {
        Ok(d) => d,
        Err(DavError::TokenExpired) if !full => {
            full = true;
            client.sync_collection(list, "")?
        }
        Err(e) => return Err(e),
    };

    let mut next = Cursor {
        ctag: state.ctag,
        sync_token: delta.sync_token,
        items: if full {
            BTreeMap::new()
        } else {
            old.items.clone()
        },
    };
    for id in &delta.deleted {
        next.items.remove(id);
    }

    let mut to_fetch = Vec::new();
    let mut expected_etags = BTreeMap::new();
    for (id, etag) in delta.changed {
        if let Some(item) = old.items.get(&id).filter(|i| i.etag == etag) {
            next.items.insert(id, item.clone());
            continue;
        }
        if client.is_written_etag(list, &id, &etag) {
            let uid = old
                .items
                .get(&id)
                .map(|i| i.uid.clone())
                .or_else(|| prior_by_id.get(&id).map(|(u, _)| u.clone()))
                .unwrap_or_default();
            if !uid.is_empty() {
                next.items.insert(id, Resource { uid, etag });
                continue;
            }
        }
        // On cold bootstrap, skip downloading VTODOs whose id+ETag already match SQLite.
        if full {
            if let Some((uid, rev)) = prior_by_id.get(&id) {
                if rev == &etag {
                    next.items.insert(
                        id,
                        Resource {
                            uid: uid.clone(),
                            etag,
                        },
                    );
                    continue;
                }
            }
        }
        expected_etags.insert(id.clone(), etag);
        to_fetch.push(id);
    }

    let mut events = Vec::new();
    if !to_fetch.is_empty() {
        for (id, etag, raw) in client.multiget(list, &to_fetch)? {
            let Some(etag) = etag.or_else(|| expected_etags.get(&id).cloned()) else {
                continue;
            };
            // One unreadable to-do must never stall the rest of the list.
            let Ok(mut todo) =
                stagecoach_caldav::todo::todo(&raw, list, &id, Some(client.timezone()))
            else {
                continue;
            };
            todo.source = Some(raw);
            todo.revision = Some(etag.clone());
            next.items.insert(
                id,
                Resource {
                    uid: todo.uid.clone(),
                    etag: etag.clone(),
                },
            );
            let prior = prior_by_uid.get(&todo.uid).cloned().flatten();
            if prior.as_deref() == Some(etag.as_str()) {
                continue;
            }
            events.push(if todo.status.as_deref() == Some("COMPLETED") {
                DomainEvent::TodoCompletedOnPhone(Box::new(todo), prior)
            } else {
                DomainEvent::TodoEditedOnPhone(Box::new(todo), prior)
            });
        }
    }

    for (id, item) in &old.items {
        if !next.items.contains_key(id) && !item.uid.is_empty() {
            events.push(DomainEvent::TodoDeletedOnPhone(item.uid.clone()));
        }
    }
    Ok(Some((next, events)))
}

pub(super) async fn run(client: CalDavClient, list: String, core: Arc<Core>, tx: Sender) {
    let key = format!("watch.dav.{list}");
    let mut delay = 15u64;
    loop {
        let (c, core_c, k, l) = (client.clone(), core.clone(), key.clone(), list.clone());
        let result = tokio::task::spawn_blocking(move || -> std::result::Result<_, DavError> {
            let old = load::<Cursor>(core_c.store(), &k).map_err(|_| {
                stagecoach_types::calendar::CalendarError::Service("cursor load failed".into())
            })?;
            poll(&c, &l, core_c.store(), &old)
        })
        .await;
        match result {
            Ok(Ok(Some((next, events)))) => {
                let mut success = true;
                for event in events {
                    if emit(&tx, event).await.is_err() {
                        success = false;
                        break;
                    }
                }
                if success {
                    // The cursor is durable state: SQLite is written off the worker threads.
                    let (core, key) = (core.clone(), key.clone());
                    let _ = spawn_blocking(move || save(core.store(), &key, &next)).await;
                }
                delay = 15;
            }
            Ok(Ok(None)) => delay = (delay + 5).min(30),
            failure => {
                eprintln!("watch: CalDAV unavailable, retrying");
                delay = match failure {
                    Ok(Err(DavError::RateLimited(s))) => s.clamp(15, 86400),
                    _ => (delay * 2).min(600),
                };
            }
        }
        tokio::time::sleep(Duration::from_secs(delay)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::tests::{credentials, ICS};
    use stagecoach_caldav::{DavResponse, DavTransport};
    use stagecoach_types::calendar::CalendarError;
    use std::sync::Mutex;

    struct Stub(Mutex<std::collections::VecDeque<DavResponse>>);
    impl DavTransport for Stub {
        fn request(
            &self,
            _: &str,
            _: &str,
            _: &[(&str, &str)],
            _: Option<&str>,
        ) -> std::result::Result<DavResponse, CalendarError> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected DAV call"))
        }
    }

    #[test]
    fn report_expiry_multiget_echo_and_deletion() {
        let file = credentials();
        let props = |n| DavResponse {
            status: 207,
            etag: None,
            retry_after: None,
            body: format!(
                r#"<multistatus xmlns="DAV:" xmlns:cs="http://calendarserver.org/ns/"><response><cs:getctag>{n}</cs:getctag><sync-token>t{n}</sync-token></response></multistatus>"#
            ),
        };
        let report = |n, row: &str| DavResponse {
            status: 207,
            etag: None,
            retry_after: None,
            body: format!(
                r#"<multistatus xmlns="DAV:"><response><href>/dav/Tasks/x.ics</href>{row}</response><sync-token>t{n}</sync-token></multistatus>"#
            ),
        };
        let stub = Stub(Mutex::new(
            [
                props(1),
                DavResponse {
                    status: 403,
                    etag: None,
                    retry_after: None,
                    body: String::new(),
                },
                report(1, "<propstat><prop><getetag>\"one\"</getetag></prop></propstat>"),
                DavResponse {
                    status: 207,
                    etag: None,
                    retry_after: None,
                    body: format!(
                        r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:href>/dav/Tasks/x.ics</d:href><d:propstat><d:prop><d:getetag>"one"</d:getetag><c:calendar-data>{ICS}</c:calendar-data></d:prop></d:propstat></d:response></d:multistatus>"#
                    ),
                },
                props(1),
                // update(): preflight GET, conditional PUT -> ETag "two", readback GET
                DavResponse {
                    status: 200,
                    etag: Some("one".into()),
                    retry_after: None,
                    body: ICS.into(),
                },
                DavResponse {
                    status: 204,
                    etag: Some("two".into()),
                    retry_after: None,
                    body: String::new(),
                },
                DavResponse {
                    status: 200,
                    etag: Some("two".into()),
                    retry_after: None,
                    body: ICS.into(),
                },
                props(2),
                report(2, "<propstat><prop><getetag>\"two\"</getetag></prop></propstat>"),
                props(3),
                report(3, "<status>HTTP/1.1 404 Not Found</status>"),
                DavResponse {
                    status: 429,
                    etag: None,
                    retry_after: Some(99),
                    body: String::new(),
                },
            ]
            .into(),
        ));
        let client = CalDavClient::with_transport(
            stagecoach_caldav::Config {
                home: "http://127.0.0.1:9/dav/".into(),
                secret_file: file.path().into(),
                timezone: "UTC".into(),
                timeout: Duration::from_secs(3),
            },
            stub,
        )
        .unwrap();
        let store = stagecoach_store::SqliteStore::in_memory().unwrap();
        let old = Cursor {
            sync_token: "stale".into(),
            ..Default::default()
        };
        let (first, events) = poll(&client, "Tasks", &store, &old).unwrap().unwrap();
        assert!(matches!(
            events.as_slice(),
            [DomainEvent::TodoCompletedOnPhone(todo, None)] if todo.revision.as_deref() == Some("one")
        ));
        assert!(poll(&client, "Tasks", &store, &first).unwrap().is_none());
        let mut updated =
            stagecoach_caldav::todo::todo(ICS, "Tasks", "x.ics", Some("UTC")).unwrap();
        updated.revision = Some("one".into());
        use stagecoach_types::calendar::CalendarBackend;
        assert!(client.update(&updated, "one", false).is_ok());
        // Echo of our own write to ETag "two" is suppressed without calling multiget.
        let (second, events) = poll(&client, "Tasks", &store, &first).unwrap().unwrap();
        assert_eq!(second.items["x.ics"].etag, "two");
        assert!(events.is_empty());
        let (third, events) = poll(&client, "Tasks", &store, &second).unwrap().unwrap();
        assert!(
            matches!(&events[..], [DomainEvent::TodoDeletedOnPhone(uid)] if uid == "test-task")
        );
        assert!(third.items.is_empty());
        assert!(matches!(
            poll(&client, "Tasks", &store, &third),
            Err(DavError::RateLimited(99))
        ));
    }
}
