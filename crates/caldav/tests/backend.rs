use stagecoach_caldav::{
    dav, source, time, CalDavClient, Config, DavError, DavResponse, DavTransport,
};
use stagecoach_types::calendar::*;
use std::{
    collections::VecDeque,
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default, Clone)]
struct RecordedCall {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
}

#[derive(Default, Clone)]
struct Stub {
    replies: Arc<Mutex<VecDeque<DavResponse>>>,
    calls: Arc<Mutex<Vec<RecordedCall>>>,
}

impl Stub {
    fn push(&self, status: u16, etag: Option<&str>, body: impl Into<String>) {
        self.replies.lock().unwrap().push_back(DavResponse {
            status,
            etag: etag.map(dav::normalize_etag),
            retry_after: None,
            body: body.into(),
        });
    }

    fn push_rate_limited(&self, retry_after: u64) {
        self.replies.lock().unwrap().push_back(DavResponse {
            status: 429,
            etag: None,
            retry_after: Some(retry_after),
            body: String::new(),
        });
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl DavTransport for Stub {
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Result<DavResponse, CalendarError> {
        self.calls.lock().unwrap().push(RecordedCall {
            method: method.into(),
            url: url.into(),
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            body: body.map(str::to_owned),
        });
        let mut resp = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected CalDAV request");
        if resp.body == "__last_put_body__" {
            let calls = self.calls.lock().unwrap();
            let last_put = calls
                .iter()
                .rev()
                .find(|c| c.method == "PUT")
                .expect("expected prior PUT");
            resp.body = last_put.body.clone().unwrap();
        }
        Ok(resp)
    }
}

fn adapter() -> (CalDavClient<Stub>, Stub) {
    let stub = Stub::default();
    let client = CalDavClient::with_transport(
        Config {
            home: "https://caldav.example.test/dav/user/".into(),
            secret_file: "unused.secret".into(),
            timezone: "Australia/Sydney".into(),
            timeout: Duration::from_secs(5),
        },
        stub.clone(),
    )
    .unwrap();
    (client, stub)
}

const FROM: &str = "2026-11-15T00:00:00Z";
const TO: &str = "2026-11-16T00:00:00Z";

const EVENT_ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nX-PRIVATE:preserved\r\nBEGIN:VEVENT\r\nUID:event-1\r\nSUMMARY:Meeting\\, hello\r\nDTSTART:20261115T010000Z\r\nDTEND:20261115T020000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

const TODO_ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nX-APPLE-EXTRA:keep\r\nBEGIN:VTODO\r\nUID:todo-1\r\nSUMMARY:Pay invoice\r\nDESCRIPTION:Due soon\r\nDUE;VALUE=DATE:20261120\r\nSTATUS:NEEDS-ACTION\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";

fn xml_items(cal: &str, items: &[(&str, &str, &str)]) -> String {
    let mut out =
        String::from(r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">"#);
    for (id, etag, raw) in items {
        out.push_str(&format!(
            r#"<d:response><d:href>/dav/user/{cal}/{id}</d:href><d:propstat><d:prop><d:getetag>"{etag}"</d:getetag><c:calendar-data>{}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
            dav::xml_escape(raw)
        ));
    }
    out.push_str("</d:multistatus>");
    out
}

#[test]
fn calendars_discovers_only_real_calendars_and_component_sets() {
    let (cal, stub) = adapter();
    stub.push(
        207,
        None,
        r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/dav/user/</d:href>
    <d:propstat><d:prop><d:displayname>Home</d:displayname><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/user/Inbox/</d:href>
    <d:propstat><d:prop><d:displayname>Inbox</d:displayname><d:resourcetype><d:collection/><c:calendar/><c:schedule-inbox/></d:resourcetype></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/user/work/</d:href>
    <d:propstat><d:prop><d:displayname>Work</d:displayname><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><c:supported-calendar-component-set><c:comp name="VEVENT"/></c:supported-calendar-component-set></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/user/tasks/</d:href>
    <d:propstat><d:prop><d:displayname>Tasks</d:displayname><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><c:supported-calendar-component-set><c:comp name="VTODO"/></c:supported-calendar-component-set></d:prop></d:propstat>
  </d:response>
</d:multistatus>"#,
    );
    let list = cal.calendars().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].id, "work");
    assert_eq!(list[0].name, "Work");
    assert!(list[0].accepts(Component::Event));
    assert!(!list[0].accepts(Component::Todo));
    assert_eq!(list[1].id, "tasks");
    assert_eq!(list[1].name, "Tasks");
    assert!(list[1].accepts(Component::Todo));
    assert!(!list[1].accepts(Component::Event));
}

#[test]
fn events_expand_and_free_busy_handle_all_day_transparent_cancelled_and_expanded_recurrence() {
    let (cal, stub) = adapter();
    let expanded_ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:series-1\r\nRECURRENCE-ID:20261115T030000Z\r\nSUMMARY:Standup\r\nDTSTART:20261115T030000Z\r\nDTEND:20261115T033000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let transparent_ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:free-1\r\nSUMMARY:Reminder\r\nDTSTART:20261115T040000Z\r\nDTEND:20261115T050000Z\r\nTRANSP:TRANSPARENT\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let cancelled_ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:cancel-1\r\nSUMMARY:Cancelled\r\nDTSTART:20261115T060000Z\r\nDTEND:20261115T070000Z\r\nSTATUS:CANCELLED\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    stub.push(
        207,
        None,
        r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response><d:href>/dav/user/work/</d:href><d:propstat><d:prop><d:displayname>Work</d:displayname><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><c:supported-calendar-component-set><c:comp name="VEVENT"/></c:supported-calendar-component-set></d:prop></d:propstat></d:response>
  <d:response><d:href>/dav/user/tasks/</d:href><d:propstat><d:prop><d:displayname>Tasks</d:displayname><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><c:supported-calendar-component-set><c:comp name="VTODO"/></c:supported-calendar-component-set></d:prop></d:propstat></d:response>
</d:multistatus>"#,
    );
    stub.push(
        207,
        None,
        xml_items(
            "work",
            &[
                ("a.ics", "e1", EVENT_ICS),
                ("b.ics", "e2", expanded_ics),
                ("c.ics", "e3", transparent_ics),
                ("d.ics", "e4", cancelled_ics),
            ],
        ),
    );
    let busy = cal.free_busy(FROM, TO).unwrap();
    assert_eq!(busy.len(), 2);
    assert_eq!(busy[0].start, "2026-11-15T01:00:00+00:00");
    assert_eq!(busy[0].end, "2026-11-15T02:00:00+00:00");
    assert_eq!(busy[1].start, "2026-11-15T03:00:00+00:00");
    assert_eq!(busy[1].end, "2026-11-15T03:30:00+00:00");
    // Unexpanded recurring series still fails closed in busy_events.
    let unexpanded_ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:rrule-1\r\nSUMMARY:Weekly\r\nDTSTART:20261115T010000Z\r\nDTEND:20261115T020000Z\r\nRRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let ev = stagecoach_caldav::event::vevents(
        unexpanded_ics,
        "work",
        "r.ics",
        None,
        "Australia/Sydney",
        false,
    )
    .unwrap();
    assert!(time::busy_events(&ev, Some("Australia/Sydney"), FROM, TO).is_err());
}

#[test]
fn todos_census_isolates_unreadable_items_and_skips_non_todos() {
    let (cal, stub) = adapter();
    stub.push(405, None, "");
    stub.push(
        207,
        None,
        xml_items(
            "tasks",
            &[
                ("ok.ics", "tag1", TODO_ICS),
                ("bad.ics", "tag2", "NOT-VALID-ICAL"),
                ("ev.ics", "tag3", EVENT_ICS),
            ],
        ),
    );
    let census = cal.todos("tasks").unwrap();
    assert_eq!(census.todos.len(), 1);
    assert_eq!(census.todos[0].uid, "todo-1");
    assert_eq!(census.todos[0].id, "ok.ics");
    assert_eq!(census.todos[0].revision.as_deref(), Some("tag1"));
    assert_eq!(census.unreadable, vec!["bad.ics"]);
}

#[test]
fn event_uids_and_has_event_uid_parse_uid_responses() {
    let (cal, stub) = adapter();
    stub.push(207, None, xml_items("work", &[("a.ics", "e1", EVENT_ICS)]));
    let uids = cal.event_uids("work").unwrap();
    assert!(uids.contains("event-1"));

    stub.push(207, None, xml_items("work", &[("a.ics", "e1", EVENT_ICS)]));
    assert!(cal.has_event_uid("work", "event-1").unwrap());
    let calls = stub.calls();
    assert_eq!(calls[0].url, "https://caldav.example.test/dav/user/work/");
    assert!(calls[1].body.as_deref().unwrap().contains("text-match"));
}

#[test]
fn create_update_delete_and_echo_suppression_use_conditional_headers() {
    let (cal, stub) = adapter();
    // Create a VTODO with If-None-Match: *
    let mut item = Event {
        id: String::new(),
        uid: "new-todo-1".into(),
        recurrence_id: None,
        recurring: false,
        component: Component::Todo,
        timezone: Some("Australia/Sydney".into()),
        organizer: None,
        sequence: 0,
        status: Some("NEEDS-ACTION".into()),
        transparency: None,
        calendar: "tasks".into(),
        title: "Book checkup".into(),
        start: None,
        end: None,
        due: Some(EventTime::Date("2026-11-20".into())),
        completed: None,
        priority: None,
        location: None,
        description: Some("Call clinic".into()),
        attendees: vec![],
        recurrence: None,
        revision: None,
        source: None,
        busy: false,
    };
    stub.push(201, Some("\"v1\""), "");
    stub.push(200, Some("\"v1\""), "__last_put_body__");
    let created = cal.create(&item, false).unwrap();
    let CalendarMutation::Applied {
        object_id,
        event: Some(created_ev),
    } = created
    else {
        panic!("expected Applied");
    };
    assert_eq!(object_id, "new-todo-1.ics");
    assert_eq!(created_ev.revision.as_deref(), Some("v1"));
    assert!(cal.is_written_etag("tasks", &object_id, "\"v1\""));
    assert!(cal.is_written_etag("tasks", &object_id, "v1"));

    // Update the VTODO conditionally with If-Match: "v1"
    item = created_ev;
    item.status = Some("COMPLETED".into());
    item.completed = Some("2026-11-15T01:00:00Z".into());
    item.source = None;
    // Preflight GET, PUT If-Match, Readback GET
    stub.push(200, Some("\"v1\""), "__last_put_body__");
    stub.push(204, Some("\"v2\""), "");
    stub.push(200, Some("\"v2\""), "__last_put_body__");
    let updated = cal.update(&item, "v1", false).unwrap();
    assert!(matches!(
        updated,
        CalendarMutation::Applied {
            event: Some(ref e),
            ..
        } if e.revision.as_deref() == Some("v2") && e.status.as_deref() == Some("COMPLETED")
    ));
    assert!(cal.is_written_etag("tasks", &object_id, "v2"));

    // VTODO delete is strictly refused.
    stub.push(200, Some("\"v2\""), "__last_put_body__");
    assert!(cal.delete("tasks", &object_id, "v2", false).is_err());

    // VEVENT 412 conflict surfaces as CalendarError::Conflict.
    stub.push(200, Some("\"e1\""), EVENT_ICS);
    let ev = cal.get("work", "a.ics").unwrap();
    let mut edited = ev.clone();
    edited.title = "Updated".into();
    edited.source = None;
    stub.push(200, Some("\"e1\""), EVENT_ICS);
    stub.push(412, None, "");
    assert!(matches!(
        cal.update(&edited, "e1", false),
        Err(CalendarError::Conflict(_))
    ));

    // VEVENT delete sends DELETE If-Match and verifies 404.
    stub.push(200, Some("\"e1\""), EVENT_ICS);
    stub.push(204, None, "");
    stub.push(404, None, "");
    assert!(matches!(
        cal.delete("work", "a.ics", "e1", false),
        Ok(CalendarMutation::Applied { event: None, .. })
    ));
}

#[test]
fn sync_collection_multiget_and_secret_file_checks() {
    let (cal, stub) = adapter();
    stub.push(
        207,
        None,
        r#"<d:multistatus xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/"><d:response><d:propstat><d:prop><cs:getctag>c1</cs:getctag><d:sync-token>tok1</d:sync-token></d:prop></d:propstat></d:response></d:multistatus>"#,
    );
    let state = cal.propfind_ctag("tasks").unwrap();
    assert_eq!(state.ctag.as_deref(), Some("c1"));
    assert_eq!(state.sync_token.as_deref(), Some("tok1"));

    stub.push(403, None, "");
    assert!(matches!(
        cal.sync_collection("tasks", "stale"),
        Err(DavError::TokenExpired)
    ));

    stub.push_rate_limited(42);
    assert!(matches!(
        cal.sync_collection("tasks", "tok1"),
        Err(DavError::RateLimited(42))
    ));

    stub.push(
        207,
        None,
        r#"<d:multistatus xmlns:d="DAV:">
  <d:response><d:href>/dav/user/tasks/a.ics</d:href><d:propstat><d:prop><d:getetag>"t1"</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
  <d:response><d:href>/dav/user/tasks/gone.ics</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response>
  <d:sync-token>tok2</d:sync-token>
</d:multistatus>"#,
    );
    let delta = cal.sync_collection("tasks", "tok1").unwrap();
    assert_eq!(delta.sync_token, "tok2");
    assert_eq!(delta.changed, vec![("a.ics".into(), "t1".into())]);
    assert_eq!(delta.deleted, vec!["gone.ics".to_owned()]);
    // Verify RFC 6578: sync-collection sends no Depth header.
    let last = stub.calls().pop().unwrap();
    assert!(!last
        .headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("Depth")));

    stub.push(207, None, xml_items("tasks", &[("a.ics", "t1", TODO_ICS)]));
    let fetched = cal.multiget("tasks", &["a.ics".into()]).unwrap();
    assert_eq!(fetched.len(), 1);
    assert_eq!(fetched[0].0, "a.ics");
    assert_eq!(fetched[0].1.as_deref(), Some("t1"));

    // Secret file permissions check.
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "user@example.test\napp-pass\n").unwrap();
    std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        dav::read_secret(file.path()).unwrap(),
        ("user@example.test".into(), "app-pass".into())
    );
    std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(dav::read_secret(file.path()).is_err());
}

#[test]
fn lossless_source_patch_preserves_unknown_properties_and_free_gaps_starts_at_thirty_minutes() {
    let ev = stagecoach_caldav::event::vevents(
        EVENT_ICS,
        "work",
        "a.ics",
        Some("e1".into()),
        "Australia/Sydney",
        true,
    )
    .unwrap()
    .pop()
    .unwrap();
    let mut edited = ev.clone();
    edited.title = "Renamed".into();
    let patched = source::render(&edited, ev.source.as_deref()).unwrap();
    assert!(patched.contains("X-PRIVATE:preserved"));
    source::validate(&patched, &edited).unwrap();

    let gaps = time::free_gaps(
        &[BusyInterval {
            start: "2026-11-15T00:00:00Z".into(),
            end: "2026-11-15T00:30:00Z".into(),
        }],
        "2026-11-15T00:00:00Z",
        "2026-11-15T01:00:00Z",
    )
    .unwrap();
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].start, "2026-11-15T00:30:00+00:00");
    assert_eq!(gaps[0].end, "2026-11-15T01:00:00+00:00");
}

#[test]
fn unchanged_todo_token_reuses_census_across_clones_and_expiry_refetches() {
    let (cal, stub) = adapter();
    let token = r#"<d:multistatus xmlns:d="DAV:"><d:sync-token>v1</d:sync-token></d:multistatus>"#;
    stub.push(207, None, token);
    stub.push(
        207,
        None,
        xml_items("tasks", &[("one.ics", "v1", TODO_ICS)]),
    );
    stub.push(207, None, token);
    let first = cal.todos("tasks").unwrap();
    assert_eq!(first.todos.len(), 1);
    assert_eq!(cal.clone().todos("tasks").unwrap(), first);
    stub.push(403, None, "");
    stub.push(207, None, xml_items("tasks", &[]));
    assert!(cal.todos("tasks").unwrap().todos.is_empty());
    assert_eq!(
        stub.calls().iter().filter(|r| r.method == "REPORT").count(),
        2
    );
}
#[test]
fn floating_events_use_calendar_zone_and_fractional_times_truncate() {
    let (cal, stub) = adapter();
    let raw = EVENT_ICS
        .replace("010000Z", "120000")
        .replace("020000Z", "130000");
    stub.push(207, None, xml_items("work", &[("one.ics", "v1", &raw)]));
    let mut event = cal.events("work", FROM, TO).unwrap().remove(0);
    assert_eq!(event.timezone.as_deref(), Some("Australia/Sydney"));
    event.start = Some(EventTime::DateTime("2026-11-15T12:00:00.123+11:00".into()));
    source::precision(&event).unwrap();
    source::normalize(&mut event);
    assert_eq!(
        event.start,
        Some(EventTime::DateTime("2026-11-15T01:00:00Z".into()))
    );
}
#[test]
fn semantic_verification_preserves_unknown_fields_and_component_boundaries() {
    let edited=TODO_ICS.replace("UID:todo-1\r\nSUMMARY:Pay invoice","SUMMARY:Pay invoice\r\nDTSTAMP:20261101T000000Z\r\nCREATED:20261101T000000Z\r\nLAST-MODIFIED:20261101T000000Z\r\nUID:todo-1");
    assert!(source::equivalent(TODO_ICS, &edited));
    assert!(!source::equivalent(
        TODO_ICS,
        &edited.replace("keep", "changed")
    ));
    assert!(!source::equivalent(
        TODO_ICS,
        &edited.replace("UID:todo-1", "UID:todo-1\r\nUID:todo-1")
    ));
}

#[test]
fn changed_todo_token_merges_changed_and_deleted_resources_then_recovers_from_expiry() {
    let (cal, stub) = adapter();
    let token = |v: &str| {
        format!(r#"<d:multistatus xmlns:d="DAV:"><d:sync-token>{v}</d:sync-token></d:multistatus>"#)
    };
    stub.push(207, None, token("v1"));
    stub.push(
        207,
        None,
        xml_items(
            "tasks",
            &[("one.ics", "a", TODO_ICS), ("bad.ics", "b", "broken")],
        ),
    );
    assert_eq!(cal.todos("tasks").unwrap().unreadable, ["bad.ics"]);
    stub.push(207, None, token("v2"));
    stub.push(207,None,r#"<d:multistatus xmlns:d="DAV:"><d:sync-token>v2</d:sync-token><d:response><d:href>/dav/user/tasks/bad.ics</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response><d:response><d:href>/dav/user/tasks/one.ics</d:href><d:getetag>c</d:getetag></d:response></d:multistatus>"#);
    stub.push(
        207,
        None,
        xml_items(
            "tasks",
            &[("one.ics", "c", &TODO_ICS.replace("Pay invoice", "Paid"))],
        ),
    );
    let updated = cal.todos("tasks").unwrap();
    assert!(updated.unreadable.is_empty());
    assert_eq!(updated.todos[0].title, "Paid");
    assert!(stub.calls()[4]
        .body
        .as_ref()
        .unwrap()
        .contains("calendar-multiget"));
    stub.push(207, None, token("v3"));
    stub.push(403, None, "<valid-sync-token/>");
    stub.push(207, None, xml_items("tasks", &[]));
    assert!(cal.todos("tasks").unwrap().todos.is_empty());
    assert!(stub.calls()[7]
        .body
        .as_ref()
        .unwrap()
        .contains("calendar-query"));
}
