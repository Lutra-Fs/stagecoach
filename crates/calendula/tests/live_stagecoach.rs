//! Operator-only live acceptance of Stagecoach's own calendar write path (preflight, revision
//! checks, durable change records and undo) against a real CalDAV calendar.
//!
//! Ignored by default. Run only against calendars whose ids start with `stagecoach-test`.
//! The event test reads `STAGECOACH_LIVE_CALENDAR`; the to-do test reads its own
//! `STAGECOACH_LIVE_TODO_LIST` (default `stagecoach-test-todos`), because some servers answer
//! HTTP 403 to a VTODO on a list that only accepts VEVENT:
//!
//! ```sh
//! STAGECOACH_LIVE_CALENDAR=stagecoach-test \
//! STAGECOACH_LIVE_TODO_LIST=stagecoach-test-todos \
//!   cargo test -p stagecoach-calendula --test main live_stagecoach:: -- --ignored --nocapture
//! ```
//!
//! Optional: `STAGECOACH_CALENDULA_BINARY` (default `/opt/stagecoach/tools/bin/calendula`),
//! `STAGECOACH_CALENDULA_ACCOUNT` (default `example`). Stops at the first unexpected outcome
//! without cleanup, printing the test UID for manual inspection.
use stagecoach_calendula::{Calendula, Config};
use stagecoach_journal::calendar::{execute, Write};
use stagecoach_store::SqliteStore;
use stagecoach_types::calendar::{
    CalendarBackend, CalendarChange, CalendarMutation, Component, Event, EventTime,
};
use std::time::Duration;

fn applied(change: &CalendarChange) -> Event {
    match &change.mutation {
        Some(CalendarMutation::Applied { event: Some(e), .. }) => e.clone(),
        other => panic!("expected an applied, read-back event, got {other:?}"),
    }
}

#[test]
#[ignore]
fn live_create_update_delete_and_undo_through_stagecoach() {
    let calendar = std::env::var("STAGECOACH_LIVE_CALENDAR").expect("set STAGECOACH_LIVE_CALENDAR");
    assert!(
        calendar.starts_with("stagecoach-test"),
        "refusing writes outside stagecoach-test*"
    );
    let backend = Calendula::new(Config {
        binary: std::env::var("STAGECOACH_CALENDULA_BINARY")
            .unwrap_or_else(|_| "/opt/stagecoach/tools/bin/calendula".into())
            .into(),
        account: Some(
            std::env::var("STAGECOACH_CALENDULA_ACCOUNT").unwrap_or_else(|_| "example".into()),
        ),
        timezone: "Australia/Sydney".into(),
        timeout: Duration::from_secs(60),
    })
    .unwrap();
    let listed = backend.calendars().unwrap();
    assert_eq!(
        listed.iter().filter(|c| c.id == calendar).count(),
        1,
        "calendar not found"
    );

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.db");
    let store = SqliteStore::open(&path).unwrap();
    let uid = format!("stagecoach-live-{}", std::process::id());
    eprintln!("test UID: {uid}");
    let new = Event {
        id: String::new(),
        uid: uid.clone(),
        calendar: calendar.clone(),
        title: "Stagecoach live acceptance".into(),
        start: Some(EventTime::DateTime("2030-01-02T01:00:00Z".into())),
        end: Some(EventTime::DateTime("2030-01-02T02:00:00Z".into())),
        location: None,
        description: None,
        attendees: vec![],
        recurrence: None,
        revision: None,
        source: None,
        busy: true,
        recurrence_id: None,
        recurring: false,
        timezone: Some("UTC".into()),
        organizer: None,
        sequence: 0,
        status: None,
        transparency: None,
        due: None,
        completed: None,
        priority: None,
        component: Component::Event,
    };

    // create
    let created = execute(&backend, &store, Write::Create(new)).unwrap();
    let original = applied(&created);
    eprintln!("created {} revision {:?}", original.id, original.revision);

    // stale revision on update must be a conflict, with nothing changed
    let mut proposed = original.clone();
    proposed.title = "Stagecoach live acceptance (edited)".into();
    let stale = execute(
        &backend,
        &store,
        Write::Update {
            event: proposed.clone(),
            revision: "0000-stale".into(),
        },
    );
    assert!(
        matches!(
            stale,
            Err(stagecoach_types::calendar::CalendarError::Conflict(_))
        ),
        "stale update: {stale:?}"
    );

    // update, then undo the update
    let updated = execute(
        &backend,
        &store,
        Write::Update {
            event: proposed,
            revision: original.revision.clone().unwrap(),
        },
    )
    .unwrap();
    let edited = applied(&updated);
    assert_eq!(edited.title, "Stagecoach live acceptance (edited)");
    let undone = execute(&backend, &store, Write::Undo(updated.id)).unwrap();
    let back = applied(&undone);
    assert_eq!(back.title, "Stagecoach live acceptance");
    assert_eq!(back.uid, uid);
    eprintln!("update + undo ok");

    // delete, then undo the delete (re-creates with the same UID)
    let deleted = execute(
        &backend,
        &store,
        Write::Delete {
            calendar: calendar.clone(),
            id: back.id.clone(),
            revision: back.revision.clone().unwrap(),
        },
    )
    .unwrap();
    let restored = applied(&execute(&backend, &store, Write::Undo(deleted.id)).unwrap());
    assert_eq!(restored.uid, uid);
    eprintln!("delete + undo ok ({} -> {})", back.id, restored.id);

    // cleanup through Stagecoach: delete the restored object
    execute(
        &backend,
        &store,
        Write::Delete {
            calendar: calendar.clone(),
            id: restored.id.clone(),
            revision: restored.revision.clone().unwrap(),
        },
    )
    .unwrap();
    eprintln!("cleanup ok");
}

#[test]
#[ignore]
fn live_todo_create_complete_undo_and_cancel_through_stagecoach() {
    // A VTODO-only list: a server can refuse a VTODO on a list configured for VEVENT, so
    // this test never shares the event calendar.
    let calendar = std::env::var("STAGECOACH_LIVE_TODO_LIST")
        .unwrap_or_else(|_| "stagecoach-test-todos".into());
    assert!(
        calendar.starts_with("stagecoach-test"),
        "refusing writes outside stagecoach-test*"
    );
    let backend = Calendula::new(Config {
        binary: std::env::var("STAGECOACH_CALENDULA_BINARY")
            .unwrap_or_else(|_| "/opt/stagecoach/tools/bin/calendula".into())
            .into(),
        account: Some(
            std::env::var("STAGECOACH_CALENDULA_ACCOUNT").unwrap_or_else(|_| "example".into()),
        ),
        timezone: "Australia/Sydney".into(),
        timeout: Duration::from_secs(60),
    })
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.db");
    let store = SqliteStore::open(&path).unwrap();
    let uid = format!("stagecoach-live-todo-{}", std::process::id());
    eprintln!("test to-do UID: {uid}");
    let new = Event {
        id: String::new(),
        uid: uid.clone(),
        calendar: calendar.clone(),
        title: "Stagecoach live to-do".into(),
        start: None,
        end: None,
        due: Some(EventTime::Date("2030-03-04".into())),
        completed: None,
        priority: Some(4),
        location: None,
        description: Some("Created by the live acceptance test".into()),
        attendees: vec![],
        recurrence: None,
        revision: None,
        source: None,
        busy: false,
        recurrence_id: None,
        recurring: false,
        timezone: None,
        organizer: None,
        sequence: 0,
        status: None,
        transparency: None,
        component: Component::Todo,
    };

    // create (read back through the item API)
    let created = execute(&backend, &store, Write::Create(new)).unwrap();
    let made = applied(&created);
    assert_eq!(made.component, Component::Todo);
    assert_eq!(made.due, Some(EventTime::Date("2030-03-04".into())));
    eprintln!("created to-do {} revision {:?}", made.id, made.revision);

    // the to-do census finds it, and it never shows as busy time
    let todos = backend.todos(&calendar).unwrap();
    let todos = &todos.todos;
    assert!(todos.iter().any(|t| t.uid == uid), "to-do not in census");
    assert!(backend
        .events(&calendar, "2030-03-01T00:00:00Z", "2030-03-10T00:00:00Z")
        .unwrap()
        .is_empty());

    // complete: an update of status through the same write path
    let revision = made.revision.clone().unwrap();
    let mut done = made.clone();
    done.status = Some("COMPLETED".into());
    done.completed = Some("2030-03-01T09:30:00+00:00".into());
    let completed = execute(
        &backend,
        &store,
        Write::Update {
            event: done,
            revision,
        },
    )
    .unwrap();
    let finished = applied(&completed);
    assert_eq!(finished.status.as_deref(), Some("COMPLETED"));
    assert!(finished.completed.is_some());
    eprintln!("completed ok");

    // undo the completion: status and COMPLETED timestamp are gone
    let undone = execute(&backend, &store, Write::Undo(completed.id)).unwrap();
    let back = applied(&undone);
    assert_eq!(back.status, None);
    assert_eq!(back.completed, None);
    assert_eq!(back.uid, uid);
    eprintln!("undo completion ok");

    let revision = back.revision.clone().unwrap();
    let mut cancelled = back;
    cancelled.status = Some("CANCELLED".into());
    let change = execute(
        &backend,
        &store,
        Write::Update {
            event: cancelled,
            revision,
        },
    )
    .unwrap();
    assert_eq!(applied(&change).status.as_deref(), Some("CANCELLED"));
}

#[test]
#[ignore = "coordinator runs against stagecoach-test-todos"]
fn live_matter_intake_link_complete_and_undo() {
    use stagecoach_journal::testing::FakeMail;
    use stagecoach_mcp::{
        core::{Core, Ctx},
        registry::ActInput,
    };
    use stagecoach_types::matter::State;
    use stagecoach_types::{Kind, MailKey, Message, Store, Verdict, VerdictBody};
    let calendar = "stagecoach-test-todos";
    let backend = Calendula::new(Config {
        binary: std::env::var("STAGECOACH_CALENDULA_BINARY")
            .unwrap_or_else(|_| "/opt/stagecoach/tools/bin/calendula".into())
            .into(),
        account: Some(
            std::env::var("STAGECOACH_CALENDULA_ACCOUNT").unwrap_or_else(|_| "example".into()),
        ),
        timezone: "Australia/Sydney".into(),
        timeout: Duration::from_secs(60),
    })
    .unwrap();
    // The sibling calendar is only read. Every fixture action targets the test to-do list.
    assert!(backend
        .calendars()
        .unwrap()
        .iter()
        .any(|c| c.id == calendar));
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(dir.path().join("live.db")).unwrap();
    let key = format!(
        "m2-{}@fixture.test",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let fixture:Message=serde_json::from_value(serde_json::json!({"envelope":{"key":key,"at":{"id":"1","folder":"Inbox"},"from_name":"Fixture","from_addr":"fixture@example.test","subject":"Review matter fixture","date":"2026-11-25T00:00:00Z","seen":true,"flagged":false,"has_attachment":false},"body_text":"","attachments":[]})).unwrap();
    let mut reply = fixture.clone();
    reply.in_reply_to.push(fixture.envelope.key.clone());
    reply.envelope.key = MailKey(format!("reply-{key}"));
    let mut verdict = Verdict {
        key: fixture.envelope.key.clone(),
        policy: "fixture".into(),
        model: "fixture".into(),
        at: 0,
        score: None,
        body: VerdictBody::Judged {
            kind: Kind::UserAction,
            folder: None,
            content_class: "action".into(),
            suggest_delete: false,
            next_step: "Review the fixture".into(),
            deadline: None,
            events: vec![],
            attachment_unread: false,
        },
    };
    let mail = FakeMail::new([]);
    let sync = |set: &str| {
        let mut report = stagecoach_sync::run::Report {
            matter_set: Some(set.into()),
            ..Default::default()
        };
        stagecoach_sync::matters::apply(
            &backend,
            &store,
            &mail,
            stagecoach_sync::matters::Config {
                event_calendar: None,
                lists: Some(stagecoach_matters::live::ListScope {
                    action: calendar,
                    waiting: "stagecoach-test",
                    groups: &Default::default(),
                }),
                zone: "UTC",
                owners: &[],
                mem: &Default::default(),
            },
            false,
            &mut report,
        )
        .unwrap();
        assert!(
            store.matter_inputs().unwrap().is_empty(),
            "{:?}",
            report.matter_plan
        );
    };
    store
        .publish_matter_mail(&fixture, &verdict, "initial")
        .unwrap();
    sync("initial");
    let record = store.matters().unwrap().pop().unwrap();
    let mut event = record.cache.todo.unwrap();
    assert_eq!(event.calendar, calendar);
    let revision = event.revision.clone().unwrap();
    event.status = Some("COMPLETED".into());
    event.completed = Some("2026-11-25T00:00:00Z".into());
    // A separate client completes the task outside Stagecoach's change log.
    event.source = None;
    assert!(matches!(
        backend.update(&event, &revision, false).unwrap(),
        CalendarMutation::Applied { .. }
    ));
    sync("phone");
    assert_eq!(store.matters().unwrap()[0].matter.state, State::Done);
    verdict.key = reply.envelope.key.clone();
    store
        .publish_matter_mail(&reply, &verdict, "reply-intake")
        .unwrap();
    sync("reply-intake");
    assert_eq!(store.matters().unwrap()[0].matter.mails.len(), 2);
    assert_eq!(store.matters().unwrap()[0].matter.state, State::Open);
    let core = Core::new(
        mail,
        SqliteStore::open(dir.path().join("live.db")).unwrap(),
        vec![],
    )
    .with_calendar(Box::new(backend), "UTC".into())
    .with_todo_lists(Some(calendar.into()), Some("stagecoach-test".into()), None);
    let result = core
        .act(
            ActInput::Undo {
                set_id: "reply-intake".into(),
            },
            &Ctx::new("cli"),
        )
        .unwrap();
    assert_eq!(result["incomplete"], false, "{result}");
    let record = store.matters().unwrap().pop().unwrap();
    assert_eq!(record.matter.mails.len(), 1);
    assert_eq!(record.matter.state, State::Done);
    assert_eq!(
        record.cache.todo.unwrap().status.as_deref(),
        Some("COMPLETED")
    );
}
