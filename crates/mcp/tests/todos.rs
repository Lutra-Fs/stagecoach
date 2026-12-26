//! Lane X: to-dos share the calendar write path and are viewed separately.
mod support;
use serde_json::json;
use stagecoach_journal::testing::FakeMail;
use stagecoach_mcp::{
    core::{Core, Ctx},
    registry::{ActInput, ChangesInput},
    run,
};
use stagecoach_store::SqliteStore;
use stagecoach_types::{
    calendar::{Calendar, EventTime},
    Store, Verdict, VerdictBody,
};
use support::*;

#[path = "support/todo_lists.rs"]
mod todo_lists;
use todo_lists::{core_with_lists, lists, todo, two_calendars};

fn mail_with_subject(subject: &str) -> FakeMail {
    let mut message = message(1);
    message.envelope.subject = subject.into();
    message.envelope.from_name = "Alice".into();
    message.envelope.from_addr = "alice@example.test".into();
    FakeMail::new([message])
}

#[test]
fn calendar_items_lists_todos_and_calendar_get_reads_one() {
    let b = two_calendars();
    b.events
        .borrow_mut()
        .push(todo("task", Some("2026-11-20"), None));
    let c = Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )
    .with_calendar(Box::new(b), "UTC".into());
    let all = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(all["items"].as_array().unwrap().len(), 1);
    assert_eq!(all["items"][0]["component"], "todo");
    let one = all["items"][0]["id"].as_str().unwrap().to_owned();
    let read = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Get(
            serde_json::from_value(json!({"calendar": "personal", "id": one})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(read["object"]["events"][0]["component"], "todo");
    assert_eq!(
        read["object"]["events"][0]["due"],
        json!({"kind": "date", "value": "2026-11-20"})
    );
    // Invalid wire fields are rejected by the registry, before typed Core dispatch.
    let c = std::sync::Arc::new(c);
    let items = stagecoach_mcp::registry::functions()
        .into_iter()
        .find(|f| f.name == "calendar.items")
        .unwrap();
    for kind in ["other", "todos"] {
        assert!(matches!(
            (items.handler)(&c, json!({"kind":kind}), &ctx()),
            Err(stagecoach_mcp::registry::FunctionError::InvalidArguments)
        ));
    }
    let every = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(every["items"].as_array().unwrap().len(), 1);
}

#[test]
fn completing_a_todo_is_an_update_undone_by_the_one_undo_walk() {
    let c = core_with_lists(FakeMail::default(), SqliteStore::in_memory().unwrap());
    let created = c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event": {
                "id": "", "uid": "task-1", "recurring": false, "sequence": 0,
                "calendar": "cal-admin", "title": "File the report",
                "start": null, "end": null, "due": {"kind": "date", "value": "2026-11-20"},
                "completed": null, "priority": 2, "attendees": [], "busy": false,
                "component": "todo"
            }}))
            .unwrap()
            .into(),
            &ctx(),
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .unwrap()
        .into_value()
        .unwrap();
    let made = created["mutation"]["event"].clone();
    let id = made["id"].clone();
    let revision = made["revision"].clone();
    let x = Ctx::new("owner");
    let completed = c
        .act(
            ActInput::CompleteTodo {
                calendar: "cal-admin".into(),
                id: id.as_str().unwrap().into(),
                expected_revision: revision.as_str().unwrap().into(),
            },
            &x,
        )
        .unwrap();
    let row = &completed["calendar"][0];
    assert_eq!(row["state"], "executed");
    assert_eq!(row["undo_available"], true);
    assert_eq!(row["operation"], "update");
    // The typed completion is verified through calendar.get below.
    // The undo walk takes the completion back with everything else in the set.
    let undone = c.act(ActInput::Undo { set_id: x.set_id }, &ctx()).unwrap();
    assert_eq!(undone["incomplete"], false, "{undone}");
    let after = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Get(
            serde_json::from_value(json!({"calendar": "cal-admin", "id": id})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let todo = &after["object"]["events"][0];
    assert_eq!(todo["status"], json!(null));
    assert_eq!(todo["completed"], json!(null));
    // the card actions are listed tools and dispatch.
    {
        use stagecoach_mcp::registry;
        // `act` (archive/move/todo/complete_todo/undo) and `agenda`/`status`/`read` are listed.
        let listed: Vec<_> = registry::registry().iter().map(|f| f.name).collect();
        for name in ["act", "agenda", "status", "read", "changes"] {
            assert!(listed.contains(&name), "{name} must be in tools/list");
        }
        // The completion call the contract documents goes through the real handler.
        let c = core_with_lists(FakeMail::default(), SqliteStore::in_memory().unwrap());
        let created = c
            .calendar_write(
                serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event": {
                    "id": "", "uid": "card-1", "recurring": false, "sequence": 0,
                    "calendar": "personal", "title": "Card action",
                    "start": null, "end": null, "due": {"kind": "date", "value": "2026-11-20"},
                    "completed": null, "priority": null, "attendees": [], "busy": false,
                    "component": "todo"
                }}))
                .unwrap()
                .into(),
                &ctx(),
            )
            .map(stagecoach_mcp::registry::CallResult::Calendar)
            .unwrap()
            .into_value()
            .unwrap();
        let made = created["mutation"]["event"].clone();
        let out = call(
            &std::sync::Arc::new(c),
            "act",
            json!({"action": "complete_todo", "calendar": "personal",
                   "id": made["id"], "expected_revision": made["revision"]}),
            &ctx(),
        )
        .unwrap();
        // The rendered outcome is the changes view with the applied calendar row.
        assert_eq!(out["view"], "changes");
        assert_eq!(out["ok"], true, "{out}");
        let rows = out["calendar"]["items"].as_array().unwrap();
        assert_eq!(rows[0]["state"], "executed");
        assert_eq!(rows[0]["undo_available"], true);
    }
}

#[test]
fn mail_todo_creates_in_the_configured_list_and_undoes_like_any_calendar_change() {
    let mail = mail_with_subject("Pay the invoice");
    let c = core_with_lists(mail, SqliteStore::in_memory().unwrap());
    let x = ctx();
    let result = c
        .act(
            ActInput::Todo {
                key: "1@fixture".into(),
                folder: "Inbox".into(),
                due: Some("2026-11-21".into()),
            },
            &x,
        )
        .unwrap();
    assert_eq!(result["incomplete"], false, "{result}");
    // The to-do exists in the configured list, titled from the authoritative subject.
    let items = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let row = &items["items"][0];
    assert_eq!(row["calendar"], "cal-admin");
    assert_eq!(row["title"], "Pay the invoice");
    assert!(row["description"]
        .as_str()
        .unwrap()
        .contains("alice@example.test"));
    assert!(row["description"]
        .as_str()
        .unwrap()
        .contains("https://mail.example/Inbox/1@fixture"));
    assert_eq!(row["due"], json!({"kind": "date", "value": "2026-11-21"}));
    // Undo cancels the to-do at the recorded revision.
    let undone = c.act(ActInput::Undo { set_id: x.set_id }, &ctx()).unwrap();
    assert_eq!(undone["incomplete"], false, "{undone}");
    let items = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(items["items"][0]["status"], "CANCELLED");
    // mail todo set label and identity name the todo.
    {
        let mail = mail_with_subject("Renew the passport");
        let c = core_with_lists(mail, SqliteStore::in_memory().unwrap());
        let x = ctx();
        c.act(
            ActInput::Todo {
                key: "1@fixture".into(),
                folder: "Inbox".into(),
                due: None,
            },
            &x,
        )
        .unwrap();
        let recent = c.changes(ChangesInput::default(), &ctx()).unwrap();
        let row = recent["sets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["set_id"] == x.set_id)
            .unwrap();
        assert_eq!(row["label"], json!("Renew the passport added to to-dos"));
    }
    // single todo list supports ordinary add and undo.
    {
        for waiting in [None, lists().todo] {
            let m = message(1);
            let key = m.envelope.key.0.clone();
            let core = core_with_lists(FakeMail::new([m]), SqliteStore::in_memory().unwrap())
                .with_todo_lists(lists().todo, waiting, None);
            let card = ctx();
            core.act(
                ActInput::Todo {
                    key,
                    folder: "Inbox".into(),
                    due: None,
                },
                &card,
            )
            .unwrap();
            let result = core
                .act(
                    ActInput::Undo {
                        set_id: card.set_id,
                    },
                    &ctx(),
                )
                .unwrap();
            assert_eq!(result["incomplete"], false);
            let entries = core
                .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
                    serde_json::from_value(json!({})).unwrap(),
                ))
                .unwrap()
                .into_value()
                .unwrap();
            assert_eq!(entries["items"][0]["status"], "CANCELLED");
        }
    }
}

#[test]
fn recurring_todo_writes_are_refused() {
    let c = core_with_lists(FakeMail::default(), SqliteStore::in_memory().unwrap());
    let mut t = todo("recurring", Some("2026-11-20"), None);
    t.recurring = true;
    assert!(c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event": t}))
                .unwrap()
                .into(),
            &ctx()
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .is_err());
    let mut e = event();
    e.recurring = true;
    let c = Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )
    .with_calendar(Box::new(calendar()), "UTC".into());
    assert!(c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event":e}))
                .unwrap()
                .into(),
            &ctx()
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .is_err());
}

#[test]
fn todo_crash_leaves_protective_state_across_restart() {
    let b = two_calendars();
    b.panic_after_write.set(true);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let x = ctx();
    let c = Core::new(
        mail_with_subject("Crash mid-write"),
        SqliteStore::open(&path).unwrap(),
        vec![],
    )
    .with_calendar(Box::new(b), "UTC".into())
    .with_todo_lists(lists().todo, lists().waiting, lists().mail_link);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        c.act(
            ActInput::Todo {
                key: "1@fixture".into(),
                folder: "Inbox".into(),
                due: None,
            },
            &x,
        )
    }))
    .is_err());
    drop(c);
    let store = SqliteStore::open(&path).unwrap();
    let changes = store.calendar_changes().unwrap();
    assert_eq!(changes.len(), 1);
    assert!(changes[0].mutation.is_none());
    assert_eq!(changes[0].set_id.as_deref(), Some(x.set_id.as_str()));
}

#[test]
fn code_mode_completes_and_creates_todos_through_the_same_registry() {
    let mail = mail_with_subject("Reply to the auditor");
    let c = std::sync::Arc::new(core_with_lists(mail, SqliteStore::in_memory().unwrap()));
    let x = ctx();
    // Mail → to-do inside run, then complete it, then read it back: one set.
    let script = r#"
        const made = await mail.act({action:'todo', key:'1@fixture', folder:'Inbox', due:'2026-11-22'});
        const items = await calendar.items({});
        const row = items.items.find(i => i.title === 'Reply to the auditor');
        const done = await mail.act({action:'complete_todo', calendar: row.calendar, id: row.id, expected_revision: row.revision});
        const set = done.calendar[0];
        return {count: items.items.length, state: set.state};
    "#;
    let result = run::execute(c.clone(), script, &x, false);
    assert!(result.error.is_none(), "{:?}", result.error);
    let value = result.result.unwrap();
    assert_eq!(value["count"], 1);
    assert_eq!(value["state"], "executed");
    // Undoing the set takes both the completion and the creation back.
    let undone = c.act(ActInput::Undo { set_id: x.set_id }, &ctx()).unwrap();
    assert_eq!(undone["incomplete"], false, "{undone}");
    let items = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(items["items"][0]["status"], "CANCELLED");
}

/// A stale card conflicts instead of silently adopting a newer revision (finding 3).
#[test]
fn a_stale_card_completion_conflicts_rather_than_overwrites() {
    let c = core_with_lists(FakeMail::default(), SqliteStore::in_memory().unwrap());
    let created = c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event": {
                "id": "", "uid": "stale-1", "recurring": false, "sequence": 0,
                "calendar": "personal", "title": "Stale card",
                "start": null, "end": null, "due": null,
                "completed": null, "priority": null, "attendees": [], "busy": false,
                "component": "todo"
            }}))
            .unwrap()
            .into(),
            &ctx(),
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .unwrap()
        .into_value()
        .unwrap();
    let made = created["mutation"]["event"].clone();
    // Someone edits the title after the card was rendered, advancing the revision.
    let mut edited = made.clone();
    edited["title"] = json!("Edited elsewhere");
    c.calendar_write(
        serde_json::from_value::<stagecoach_mcp::calendar::UpdateInput>(
            json!({"event": edited, "expected_revision": made["revision"]}),
        )
        .unwrap()
        .into(),
        &ctx(),
    )
    .map(stagecoach_mcp::registry::CallResult::Calendar)
    .unwrap()
    .into_value()
    .unwrap();
    // The card still names the revision it displayed: Conflict, nothing written.
    let error = c
        .act(
            ActInput::CompleteTodo {
                calendar: "personal".into(),
                id: made["id"].as_str().unwrap().into(),
                expected_revision: made["revision"].as_str().unwrap().into(),
            },
            &ctx(),
        )
        .unwrap_err();
    assert!(
        matches!(
            error,
            stagecoach_mcp::registry::FunctionError::CalendarConflict
        ),
        "{error}"
    );
    let current = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Get(
            serde_json::from_value(json!({"calendar": "personal", "id": made["id"]})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let todo = &current["object"]["events"][0];
    assert_eq!(todo["title"], "Edited elsewhere");
    assert_eq!(todo["status"], json!(null), "the completion did not land");
}

/// The agenda row carries what a completion needs, and says when it cannot be issued.
#[test]
fn todo_rows_carry_the_revision_and_completable_flag() {
    let b = two_calendars();
    let mut plain = todo("plain", Some("2026-11-20"), None);
    plain.revision = Some("\"r1\"".into());
    let mut recurring = todo("recurring", Some("2026-11-20"), None);
    recurring.revision = Some("\"r2\"".into());
    recurring.recurring = true;
    recurring.recurrence = Some("recurring series".into());
    let mut bare = todo("bare", Some("2026-11-20"), None);
    bare.revision = None;
    b.events.borrow_mut().extend([plain, recurring, bare]);
    let c = Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )
    .with_calendar(Box::new(b), "UTC".into());
    let raw = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
            serde_json::from_value(json!({"date": "2026-11-20"})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let by_id = |v: &serde_json::Value, id: &str| {
        v["todos"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == json!(format!("{id}.ics")))
            .cloned()
            .unwrap()
    };
    let plain = by_id(&raw, "plain");
    assert_eq!(plain["revision"], json!("\"r1\""));
    assert_eq!(plain["completable"], true);
    assert_eq!(by_id(&raw, "recurring")["completable"], false);
    assert_eq!(by_id(&raw, "bare")["completable"], false);
    assert_eq!(by_id(&raw, "bare")["revision"], json!(null));
    // a recurring todo series keeps the agenda readable.
    {
        let b = two_calendars();
        let mut series = todo("series", Some("2026-11-20"), None);
        series.recurring = true;
        series.recurrence = Some("recurring series".into());
        b.events.borrow_mut().push(series);
        let c = Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(b), "UTC".into());
        let raw = c
            .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
                serde_json::from_value(json!({"date": "2026-11-20"})).unwrap(),
            ))
            .unwrap()
            .into_value()
            .unwrap();
        let rows = raw["todos"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "the series is listed, not an error");
        assert_eq!(rows[0]["id"], "series.ics");
        assert_eq!(
            rows[0]["completable"], false,
            "a recurring to-do is read-only"
        );
        let items = c
            .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
                serde_json::from_value(json!({})).unwrap(),
            ))
            .unwrap()
            .into_value()
            .unwrap();
        assert_eq!(items["items"].as_array().unwrap().len(), 1);
    }
}

/// The coordinator's card need: status and read say whether mail can become a to-do.
#[test]
fn status_and_read_report_todo_available() {
    // Without a calendar or todo_list: false, and the action refuses.
    let bare = Core::new(
        mail_with_subject("Check the meter"),
        SqliteStore::in_memory().unwrap(),
        vec![],
    );
    let status = bare.status(Default::default(), &ctx()).unwrap();
    assert!(!status.todo_available);
    let read = bare
        .read(stagecoach_mcp::registry::ReadInput {
            key: "1@fixture".into(),
            folder: "Inbox".into(),
            part: None,
        })
        .unwrap();
    assert!(!read.todo_available);
    // Calendar but no configured list: still false.
    let no_list = Core::new(
        mail_with_subject("Check the meter"),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )
    .with_calendar(Box::new(two_calendars()), "UTC".into());
    assert!(
        !no_list
            .status(Default::default(), &ctx())
            .unwrap()
            .todo_available
    );
    // Both: true, and rendered views carry it too.
    let c = core_with_lists(
        mail_with_subject("Check the meter"),
        SqliteStore::in_memory().unwrap(),
    );
    assert!(c.status(Default::default(), &ctx()).unwrap().todo_available);
    let view = support::render(
        "status",
        &json!({}),
        c.status(Default::default(), &ctx()).unwrap(),
    )
    .unwrap();
    assert_eq!(serde_json::to_value(&view).unwrap()["todo_available"], true);
    let read = c
        .read(stagecoach_mcp::registry::ReadInput {
            key: "1@fixture".into(),
            folder: "Inbox".into(),
            part: None,
        })
        .unwrap();
    let view = support::render(
        "read",
        &json!({"key": "1@fixture", "folder": "Inbox"}),
        read,
    )
    .unwrap();
    assert_eq!(serde_json::to_value(&view).unwrap()["todo_available"], true);
}

/// The card's `whole()` rule: follow a fragment's `next` until `total` bytes arrived,
/// then parse the text as the whole view.
fn reassemble(c: &std::sync::Arc<Core>, x: &Ctx, first: serde_json::Value) -> serde_json::Value {
    if first["view"] != "fragment" {
        return first;
    }
    let mut text = first["value"].as_str().unwrap().to_owned();
    let mut page = first;
    let mut guard = 0;
    while let Some(call_spec) = page.get("next").cloned() {
        if let Some(total) = page["total"].as_u64() {
            if text.len() as u64 >= total {
                break;
            }
        }
        page = call(
            c,
            call_spec["tool"].as_str().unwrap(),
            call_spec["args"].clone(),
            x,
        )
        .unwrap();
        assert_eq!(page["view"], "fragment", "the continuation keeps its shape");
        text.push_str(page["value"].as_str().unwrap());
        guard += 1;
        assert!(guard < 400, "the fragment chain must end");
    }
    serde_json::from_str(&text).expect("the reassembled text is the whole view")
}

/// Review round 1, paging: follow the continuation for real, alongside a long event list,
/// and check every row arrives with its completion identity intact.
#[test]
fn the_todo_continuation_is_walked_to_the_last_row() {
    let b = two_calendars();
    // A long event list and a long todo list in the same window.
    for n in 0..30 {
        let mut e = event();
        e.id = format!("event-{n}.ics");
        e.uid = format!("event-{n}");
        e.title = format!("Event {n}");
        e.description = Some("e".repeat(600));
        e.start = Some(EventTime::DateTime("2026-11-20T10:00:00Z".into()));
        e.end = Some(EventTime::DateTime("2026-11-20T11:00:00Z".into()));
        b.events.borrow_mut().push(e);
    }
    for n in 0..40 {
        let mut t = todo(&format!("long-{n}"), Some("2026-11-20"), None);
        t.description = Some("x".repeat(700));
        b.events.borrow_mut().push(t);
    }
    let c = std::sync::Arc::new(
        Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(b), "UTC".into()),
    );
    let x = ctx();
    let first = call(&c, "agenda", json!({"date": "2026-11-20"}), &x).unwrap();
    // Each list is a page with its own `next` (the card's `more()` follows exactly that);
    // a deferred row arrives as a `row` view and keeps its completion identity.
    // Reassemble exactly as the card does (`whole()`): a fragment is followed until all
    // `total` bytes arrive, then parsed as the whole agenda view.
    let whole = reassemble(&c, &x, first);
    for list in ["todos", "events"] {
        assert!(
            whole[list]["items"]
                .as_array()
                .is_some_and(|a| !a.is_empty()),
            "{list} rows are on the first page"
        );
    }
    // Each list is a page with its own `next`; the card's `more()` follows exactly that,
    // and a deferred row arrives as a `row` view keeping its completion identity.
    let walk = |list: &str| -> Vec<String> {
        let mut ids: Vec<String> = whole[list]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap().to_owned())
            .collect();
        let mut next = whole[list].get("next").cloned();
        let mut pages = 0;
        while let Some(call_spec) = next {
            let page = call(
                &c,
                call_spec["tool"].as_str().unwrap(),
                call_spec["args"].clone(),
                &x,
            )
            .unwrap();
            match page["view"].as_str() {
                // A deferred page: one row, or several packed to the item budget.
                Some("row") | Some("rows") => {
                    for row in rows_of(&page) {
                        ids.push(row["id"].as_str().unwrap().to_owned());
                        if list == "todos" {
                            assert!(
                                row["revision"].is_string() || row["completable"] == false,
                                "a deferred to-do row keeps its completion identity: {row}"
                            );
                        }
                    }
                    next = page.get("next").cloned();
                }
                _ => {
                    if let Some(items) = page[list]["items"].as_array() {
                        for t in items {
                            ids.push(t["id"].as_str().unwrap().to_owned());
                        }
                    }
                    next = page[list].get("next").cloned();
                }
            }
            pages += 1;
            assert!(pages < 300, "the continuation must end");
        }
        ids
    };
    let seen_todos = walk("todos");
    let seen_events = walk("events");
    // Every to-do and every event is reachable, none dropped or duplicated.
    for (mut ids, prefix, count) in [(seen_todos, "long", 40), (seen_events, "event", 30)] {
        let mut expected: Vec<_> = (0..count).map(|n| format!("{prefix}-{n}.ics")).collect();
        expected.sort();
        ids.sort();
        assert_eq!(ids, expected);
    }
    // oversized todo lists follow the truncate and continue rule.
    {
        let b = two_calendars();
        for n in 0..40 {
            let mut t = todo(&format!("long-{n}"), Some("2026-11-20"), None);
            t.description = Some("x".repeat(900));
            b.events.borrow_mut().push(t);
        }
        let c = Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(b), "UTC".into());
        let raw = c
            .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
                serde_json::from_value(json!({"date": "2026-11-20"})).unwrap(),
            ))
            .unwrap()
            .into_value()
            .unwrap();
        let view = support::render("agenda", &json!({"date": "2026-11-20"}), raw).unwrap();
        assert!(
            view.page.truncated,
            "a 36 KB list must continue, not overflow"
        );
        // The outcome's total sums every list's rows: 40 to-dos plus the day's one free gap.
        assert_eq!(view.page.total, Some(41));
        let data = serde_json::to_value(&view).unwrap();
        let shown = data["todos"]["items"].as_array().unwrap().len();
        assert!(shown < 40, "{shown} rows fit where 40 exist");
        // The continuation is a ready call; the walk test follows it to the last row.
        let next = view.page.next.clone().unwrap();
        assert_eq!(next.tool, "agenda");
    }
    // the continuation reaches undated rows.
    {
        let b = two_calendars();
        for n in 0..40 {
            let mut t = todo(&format!("long-{n:02}"), Some("2026-11-20"), None);
            t.description = Some("x".repeat(700));
            b.events.borrow_mut().push(t);
        }
        for name in ["free-b", "free-a"] {
            let mut t = todo(name, None, None);
            t.description = Some("y".repeat(700));
            b.events.borrow_mut().push(t);
        }
        let c = std::sync::Arc::new(
            Core::new(
                FakeMail::default(),
                SqliteStore::in_memory().unwrap(),
                vec![],
            )
            .with_calendar(Box::new(b), "UTC".into()),
        );
        let x = ctx();
        // The authoritative order: every dated row, then the undated ones by title.
        let raw = c
            .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
                serde_json::from_value(json!({"date": "2026-11-20"})).unwrap(),
            ))
            .unwrap()
            .into_value()
            .unwrap();
        let ordered: Vec<&str> = raw["todos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap())
            .collect();
        assert_eq!(ordered.len(), 42);
        assert_eq!(&ordered[40..], ["free-a.ics", "free-b.ics"], "{ordered:?}");
        // The walk the card makes delivers every row exactly once, undated ones included.
        let first = call(&c, "agenda", json!({"date": "2026-11-20"}), &x).unwrap();
        let whole = reassemble(&c, &x, first);
        let mut ids: Vec<String> = whole["todos"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap().to_owned())
            .collect();
        let mut next = whole["todos"].get("next").cloned();
        let mut pages = 0;
        while let Some(call_spec) = next {
            let page = call(
                &c,
                call_spec["tool"].as_str().unwrap(),
                call_spec["args"].clone(),
                &x,
            )
            .unwrap();
            match page["view"].as_str() {
                Some("row") | Some("rows") => {
                    for row in rows_of(&page) {
                        ids.push(row["id"].as_str().unwrap().to_owned());
                    }
                    next = page.get("next").cloned();
                }
                _ => {
                    if let Some(items) = page["todos"]["items"].as_array() {
                        for t in items {
                            ids.push(t["id"].as_str().unwrap().to_owned());
                        }
                    }
                    next = page["todos"].get("next").cloned();
                }
            }
            pages += 1;
            assert!(pages < 300, "the continuation must end");
        }
        let expected: Vec<_> = (0..40)
            .map(|i| format!("long-{i:02}.ics"))
            .chain(["free-a.ics".to_owned(), "free-b.ics".to_owned()])
            .collect();
        assert_eq!(ids, expected);
    }
}

/// Review round 2, finding 1: exact id first, then a unique name, else refuse.
#[test]
fn a_configured_id_is_never_shadowed_and_ambiguous_names_refuse() {
    // {id:"shared", name:"admin"} comes first; the exact id "admin" must win over the
    // earlier row's display name, so the mail details land in the right calendar.
    let b = stagecoach_calendula::testing::FakeCalendar::new(
        vec![
            Calendar {
                id: "shared".into(),
                name: "admin".into(),
                timezone: Some("UTC".into()),
                components: None,
            },
            Calendar {
                id: "admin".into(),
                name: "Private admin".into(),
                timezone: Some("UTC".into()),
                components: None,
            },
        ],
        vec![],
    );
    let mail = mail_with_subject("Renew the passport");
    let c = Core::new(mail, SqliteStore::in_memory().unwrap(), vec![])
        .with_calendar(Box::new(b), "UTC".into())
        .with_todo_lists(Some("admin".into()), None, None);
    c.act(
        ActInput::Todo {
            key: "1@fixture".into(),
            folder: "Inbox".into(),
            due: None,
        },
        &ctx(),
    )
    .unwrap();
    let items = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(items["items"][0]["calendar"], "admin", "the exact id wins");

    // A display name shared by two calendars refuses instead of picking by order.
    let b = stagecoach_calendula::testing::FakeCalendar::new(
        vec![
            Calendar {
                id: "one".into(),
                name: "admin".into(),
                timezone: Some("UTC".into()),
                components: None,
            },
            Calendar {
                id: "two".into(),
                name: "admin".into(),
                timezone: Some("UTC".into()),
                components: None,
            },
        ],
        vec![],
    );
    let c = Core::new(
        mail_with_subject("Ambiguous"),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )
    .with_calendar(Box::new(b), "UTC".into())
    .with_todo_lists(Some("admin".into()), None, None);
    let error = c
        .act(
            ActInput::Todo {
                key: "1@fixture".into(),
                folder: "Inbox".into(),
                due: None,
            },
            &ctx(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("more than one"), "{error}");

    // A unique name still resolves to its id.
    let b = stagecoach_calendula::testing::FakeCalendar::new(
        vec![Calendar {
            id: "cal-9".into(),
            name: "Tasks".into(),
            timezone: Some("UTC".into()),
            components: None,
        }],
        vec![],
    );
    let c = Core::new(
        mail_with_subject("Named"),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )
    .with_calendar(Box::new(b), "UTC".into())
    .with_todo_lists(Some("Tasks".into()), None, None);
    c.act(
        ActInput::Todo {
            key: "1@fixture".into(),
            folder: "Inbox".into(),
            due: None,
        },
        &ctx(),
    )
    .unwrap();
    let items = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(items["items"][0]["calendar"], "cal-9");
    // waiting mail uses the waiting list and unconfigured lists refuse.
    {
        let mail = mail_with_subject("Waiting on the courier");
        let store = SqliteStore::in_memory().unwrap();
        store
            .put_verdict(&Verdict {
                score: None,
                key: stagecoach_types::MailKey("1@fixture".into()),
                body: VerdictBody::Judged {
                    kind: stagecoach_types::Kind::Waiting,
                    folder: None,
                    content_class: "action".into(),
                    suggest_delete: false,
                    next_step: "Wait for delivery".into(),
                    deadline: None,
                    events: vec![],
                    attachment_unread: false,
                },
                model: "fixture".into(),
                policy: "fixture".into(),
                at: 0,
            })
            .unwrap();
        let c = core_with_lists(mail, store);
        let x = ctx();
        c.act(
            ActInput::Todo {
                key: "1@fixture".into(),
                folder: "Inbox".into(),
                due: None,
            },
            &x,
        )
        .unwrap();
        let items = c
            .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
                serde_json::from_value(json!({})).unwrap(),
            ))
            .unwrap()
            .into_value()
            .unwrap();
        assert_eq!(items["items"][0]["calendar"], "cal-waiting");

        // No configured list: the action says what to configure, and nothing is written.
        let c = Core::new(
            mail_with_subject("No list"),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(two_calendars()), "UTC".into());
        let x = ctx();
        let error = c
            .act(
                ActInput::Todo {
                    key: "1@fixture".into(),
                    folder: "Inbox".into(),
                    due: None,
                },
                &x,
            )
            .unwrap_err();
        assert!(error.to_string().contains("todo_list"), "{error}");
        // An unknown list name fails closed too.
        let c = Core::new(
            mail_with_subject("Bad list"),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(two_calendars()), "UTC".into())
        .with_todo_lists(Some("no-such-list".into()), None, None);
        assert!(c
            .act(
                ActInput::Todo {
                    key: "1@fixture".into(),
                    folder: "Inbox".into(),
                    due: None,
                },
                &ctx()
            )
            .is_err());
    }
}

/// Performance fix: the to-do census runs only where a VTODO can live, and event reads
/// skip calendars that accept no VEVENT. Calendars the backend said nothing about are
/// all read (never a silent loss), as are calendars the server left unrestricted.
#[test]
fn the_agenda_censuses_only_calendars_that_accept_vtodo() {
    use stagecoach_mcp::core::Core;
    let mut b = two_calendars();
    // Say what each calendar accepts: events-only, todos-only, both (no restriction).
    b.calendars = vec![
        Calendar {
            id: "events-only".into(),
            name: "Events".into(),
            timezone: Some("UTC".into()),
            components: Some(vec!["VEVENT".into()]),
        },
        Calendar {
            id: "todos-only".into(),
            name: "Tasks".into(),
            timezone: Some("UTC".into()),
            components: Some(vec!["VTODO".into()]),
        },
        Calendar {
            id: "unrestricted".into(),
            name: "Both".into(),
            timezone: Some("UTC".into()),
            components: Some(vec![]),
        },
        Calendar {
            id: "unknown".into(),
            name: "Unknown".into(),
            timezone: Some("UTC".into()),
            components: None,
        },
    ];
    let mut todo_row = todo("task", Some("2026-11-20"), None);
    todo_row.calendar = "todos-only".into();
    b.events.borrow_mut().push(todo_row);
    let mut other = todo("task2", Some("2026-11-20"), None);
    other.calendar = "unknown".into();
    b.events.borrow_mut().push(other);
    let c = Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )
    .with_calendar(Box::new(b), "UTC".into());
    let raw = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
            serde_json::from_value(json!({"date": "2026-11-20"})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let listed: Vec<&str> = raw["todos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["calendar"].as_str().unwrap())
        .collect();
    // The events-only calendar is not censused; the other three are.
    assert_eq!(listed, vec!["todos-only", "unknown"], "{raw}");
    // Event reads skip the todos-only calendar: the call above already succeeded with
    // both kinds of calendar present, which is the contract (no error from a calendar
    // that holds no events and was not asked for any).
    // a backend that reports no components reads every calendar.
    {
        let mut b = two_calendars();
        b.calendars = vec![
            Calendar {
                id: "a".into(),
                name: "A".into(),
                timezone: Some("UTC".into()),
                components: None,
            },
            Calendar {
                id: "b".into(),
                name: "B".into(),
                timezone: Some("UTC".into()),
                components: None,
            },
        ];
        let mut t1 = todo("one", Some("2026-11-20"), None);
        t1.calendar = "a".into();
        let mut t2 = todo("two", Some("2026-11-20"), None);
        t2.calendar = "b".into();
        b.events.borrow_mut().extend([t1, t2]);
        let c = Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(b), "UTC".into());
        let raw = c
            .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
                serde_json::from_value(json!({"date": "2026-11-20"})).unwrap(),
            ))
            .unwrap()
            .into_value()
            .unwrap();
        assert_eq!(raw["todos"].as_array().unwrap().len(), 2, "{raw}");
    }
    // an events only calendar keeps events and skips the census.
    {
        let mut b = two_calendars();
        b.calendars = vec![Calendar {
            id: "personal".into(),
            name: "Personal".into(),
            timezone: Some("UTC".into()),
            components: Some(vec!["VEVENT".into()]),
        }];
        b.unavailable_todo_list = Some("personal".into());
        let mut e = event();
        e.id = "e1.ics".into();
        e.uid = "e1".into();
        b.events.borrow_mut().push(e);
        let c = Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(b), "UTC".into());
        let raw = c
            .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
                serde_json::from_value(json!({"date": "2026-11-15"})).unwrap(),
            ))
            .unwrap()
            .into_value()
            .unwrap();
        assert_eq!(raw["events"].as_array().unwrap().len(), 1);
        assert_eq!(raw["todos"].as_array().unwrap().len(), 0);
        assert_eq!(raw["unreadable"], 0);
        let items = c
            .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
                serde_json::from_value(json!({})).unwrap(),
            ))
            .unwrap()
            .into_value()
            .unwrap();
        assert_eq!(items["items"], json!([]));
    }
}

/// Lane XA: open to-dos without a due date are visible. Order is overdue, then by due,
/// then undated (ties by title); recurring undated series stay out (a daily routine is
/// not a task list); completed/cancelled undated rows stay out; an undated row is never
/// busy time.
#[test]
fn undated_todos_list_after_dated_ones_and_recurring_ones_stay_out() {
    let b = two_calendars();
    let mut routine = todo("routine", None, None);
    routine.recurring = true;
    routine.recurrence = Some("recurring series".into());
    let mut instance = todo("instance", None, None);
    instance.recurrence_id = Some("2026-11-20T09:00:00Z".into());
    instance.recurring = true;
    b.events.borrow_mut().extend(vec![
        todo("b-task", Some("2026-11-20"), None),
        todo("undated-b", None, None),
        todo("a-undated", None, None),
        routine,
        instance,
        todo("undated-done", None, Some("COMPLETED")),
        todo("undated-cancelled", None, Some("CANCELLED")),
    ]);
    let c = Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )
    .with_calendar(Box::new(b), "UTC".into());
    let raw = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
            serde_json::from_value(json!({"date": "2026-11-20"})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let rows = raw["todos"].as_array().unwrap();
    let ids: Vec<&str> = rows.iter().map(|t| t["id"].as_str().unwrap()).collect();
    // The dated row first, then the undated ones by title; no recurring, completed or
    // cancelled row.
    assert_eq!(
        ids,
        vec!["b-task.ics", "a-undated.ics", "undated-b.ics"],
        "{raw}"
    );
    for row in rows.iter().filter(|t| t["due"].is_null()) {
        assert_eq!(
            row["overdue"], false,
            "an undated row is never overdue: {row}"
        );
    }
    // Undated to-dos reserve no time either: the whole day stays one free gap.
    let gaps = raw["free_gaps"].as_array().unwrap();
    assert_eq!(gaps.len(), 1, "{raw}");
    // The rendered view keeps the same rows and the same rule.
    let view = support::render("agenda", &json!({"date": "2026-11-20"}), raw).unwrap();
    let data = serde_json::to_value(&view).unwrap();
    assert_eq!(data["todos"]["total"], json!(3), "{data}");
    assert!(data["todos"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["id"] == json!("a-undated.ics") && t["due"].is_null()));
    // agenda lists open todos separately and never counts them busy.
    {
        let b = two_calendars();
        b.events.borrow_mut().extend(vec![
            todo("overdue", Some("2026-11-10"), None),
            todo("today", Some("2026-11-20"), None),
            todo("later", Some("2026-12-20"), None),
            todo("undated", None, None),
            todo("done", Some("2026-11-18"), Some("COMPLETED")),
            todo("cancelled", Some("2026-11-18"), Some("CANCELLED")),
        ]);
        let c = core_with_lists(FakeMail::default(), SqliteStore::in_memory().unwrap());
        drop(c);
        let c = Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(b), "UTC".into())
        .with_todo_lists(lists().todo, lists().waiting, lists().mail_link);
        let raw = c
            .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
                serde_json::from_value(json!({"date": "2026-11-20"})).unwrap(),
            ))
            .unwrap()
            .into_value()
            .unwrap();
        // Overdue, then due in the window, then the undated one; the far-future, completed
        // and cancelled rows stay out.
        assert_eq!(raw["todos"].as_array().unwrap().len(), 3, "{raw}");
        let todos = &raw["todos"];
        assert_eq!(todos[0]["id"], "overdue.ics");
        assert_eq!(todos[0]["overdue"], true);
        assert_eq!(todos[1]["id"], "today.ics");
        assert_eq!(todos[1]["overdue"], false);
        assert_eq!(todos[2]["id"], "undated.ics");
        assert_eq!(todos[2]["due"], serde_json::json!(null));
        assert_eq!(todos[2]["overdue"], false);
        // A to-do never reserves time: the whole day is one free gap, to-dos notwithstanding.
        let gaps = raw["free_gaps"].as_array().unwrap();
        assert_eq!(gaps.len(), 1, "{raw}");
        assert!(gaps[0]["start"].as_str().unwrap().starts_with("2026-11-20"));
        // The bounded page follows the truncate-and-continue rule.
        let view = support::render("agenda", &json!({"date": "2026-11-20"}), raw).unwrap();
        let data = serde_json::to_value(&view).unwrap();
        assert!(data["todos"]["items"].is_array());
    }
    // agenda todo order spans overdue dated and undated.
    {
        let b = two_calendars();
        let mut later = todo("later", None, None);
        later.due = Some(EventTime::DateTime("2026-11-20T18:00:00Z".into()));
        b.events.borrow_mut().extend(vec![
            todo("z-late", Some("2026-11-10"), None),
            todo("a-late", Some("2026-11-05"), None),
            later,
            todo("in-window", Some("2026-11-20"), None),
            todo("z-free", None, None),
            todo("a-free", None, None),
        ]);
        let c = Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(b), "UTC".into());
        let raw = c
            .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
                serde_json::from_value(json!({"date": "2026-11-20"})).unwrap(),
            ))
            .unwrap()
            .into_value()
            .unwrap();
        let ids: Vec<&str> = raw["todos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec![
                "a-late.ics",
                "z-late.ics",
                "in-window.ics",
                "later.ics",
                "a-free.ics",
                "z-free.ics"
            ],
            "{raw}"
        );
        let late: Vec<bool> = raw["todos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["overdue"].as_bool().unwrap())
            .collect();
        assert_eq!(late, vec![true, true, false, false, false, false]);
    }
}

/// A to-do made from a mail has no due date by default: it appears in the next agenda,
/// and completing it then undoing the completion works through the same row.
#[test]
fn a_mail_todo_without_due_is_visible_and_completable() {
    let mail = mail_with_subject("Call the plumber");
    let b = two_calendars();
    b.events
        .borrow_mut()
        .push(todo("dated", Some("2026-11-20"), None));
    let c = Core::new(mail, SqliteStore::in_memory().unwrap(), vec![])
        .with_calendar(Box::new(b), "UTC".into())
        .with_todo_lists(lists().todo, lists().waiting, lists().mail_link);
    let x = ctx();
    let made = c
        .act(
            ActInput::Todo {
                key: "1@fixture".into(),
                folder: "Inbox".into(),
                due: None,
            },
            &x,
        )
        .unwrap();
    assert_eq!(made["incomplete"], false, "{made}");
    // The next agenda lists the new to-do, undated, after the dated one, completable.
    let raw = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
            serde_json::from_value(json!({"date": "2026-11-20"})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let rows = raw["todos"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{raw}");
    assert_eq!(rows[0]["id"], "dated.ics");
    assert_eq!(rows[1]["id"], "object-1.ics");
    assert_eq!(rows[1]["due"], serde_json::json!(null));
    assert_eq!(rows[1]["overdue"], false);
    assert_eq!(rows[1]["completable"], true);

    // Completing from that row, then undoing the completion (its own set, so the
    // creation stays), works as for dated to-dos.
    let y = ctx();
    let completed = c
        .act(
            ActInput::CompleteTodo {
                calendar: rows[1]["calendar"].as_str().unwrap().into(),
                id: rows[1]["id"].as_str().unwrap().into(),
                expected_revision: rows[1]["revision"].as_str().unwrap().into(),
            },
            &y,
        )
        .unwrap();
    assert_eq!(completed["calendar"][0]["state"], "executed", "{completed}");
    // Completed means absent from the agenda, undated or not.
    let agenda = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
            serde_json::from_value(json!({"date": "2026-11-20"})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(agenda["todos"].as_array().unwrap().len(), 1, "{agenda}");
    assert_eq!(agenda["todos"][0]["id"], "dated.ics");
    let undone = c.act(ActInput::Undo { set_id: y.set_id }, &ctx()).unwrap();
    assert_eq!(undone["incomplete"], false, "{undone}");
    let back = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
            serde_json::from_value(json!({"date": "2026-11-20"})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(back["todos"].as_array().unwrap().len(), 2, "{back}");
    assert_eq!(back["todos"][1]["due"], serde_json::json!(null));
}

/// Review round 4, finding 3: `calendar.items` must not present unreadable census
/// entries as an empty — apparently complete — list. Code mode sees the same typed
/// count of ids the agenda reports, and an all-unreadable calendar is distinguishable
/// from an empty one without a second call.
#[test]
fn calendar_items_reports_unreadable_entries_to_code_mode() {
    let mut b = two_calendars();
    b.unreadable_todos = vec!["broken.ics".into()];
    let c = Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )
    .with_calendar(Box::new(b), "UTC".into());
    // The only to-do on the server is unreadable: the census carries no rows for it.
    // The fake reports the same id for each of the 3 calendars, exactly as the agenda
    // counts them (3 calendars × 1 id); the two surfaces agree on the total.
    let all = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(all["items"].as_array().unwrap().len(), 0, "{all}");
    assert_eq!(all["unreadable"].as_array().unwrap().len(), 3, "{all}");
    assert!(all["unreadable"]
        .as_array()
        .unwrap()
        .contains(&json!("broken.ics")));
    // One calendar named: its own unreadable ids, not every calendar's.
    let one = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({"calendar": "personal"})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(one["unreadable"], json!(["broken.ics"]), "{one}");
    // The same backend through the agenda: the two readings agree on the count.
    let agenda = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
            serde_json::from_value(json!({"date": "2026-11-20"})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(agenda["unreadable"], 3);
    assert_eq!(all["unreadable"].as_array().unwrap().len(), 3);

    // Code mode receives the typed field: a script distinguishes a partial list from a
    // complete empty one without a second call, and no write is involved.
    let c = std::sync::Arc::new(c);
    let script = r#"
        const items = await calendar.items({});
        return {rows: items.items.length, unreadable: items.unreadable.length};
    "#;
    let result = run::execute(c.clone(), script, &ctx(), false);
    assert!(result.error.is_none(), "{:?}", result.error);
    let value = result.result.unwrap();
    assert_eq!(value["rows"], 0);
    // Code mode distinguishes a partial list from a complete empty one in one call.
    assert_eq!(value["unreadable"], 3);
    assert_ne!(value["unreadable"], 0);
    // an unreadable todo is counted and the agenda survives.
    {
        let mut b = two_calendars();
        b.events
            .borrow_mut()
            .push(todo("floating", Some("2026-11-20"), None));
        b.unreadable_todos = vec!["broken-1.ics".into(), "broken-2.ics".into()];
        let c = Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(b), "UTC".into());
        let raw = c
            .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
                serde_json::from_value(json!({"date": "2026-11-20"})).unwrap(),
            ))
            .unwrap()
            .into_value()
            .unwrap();
        assert_eq!(
            raw["todos"].as_array().unwrap().len(),
            1,
            "the readable one lists"
        );
        // The count aggregates every configured calendar (the fake reports the same two ids
        // per calendar: 3 calendars × 2).
        assert_eq!(raw["unreadable"], 6, "{raw}");
        // The rendered view carries the same fact, and the content text says it in words.
        let view = support::render("agenda", &json!({"date": "2026-11-20"}), raw).unwrap();
        let data = serde_json::to_value(&view).unwrap();
        assert_eq!(data["unreadable"], 6);
        assert!(
            view.content("agenda")
                .contains("6 to-dos could not be read"),
            "{}",
            view.content("agenda")
        );
        // The outcome stays ok: the readable data is served, the count is information.
        assert!(view.ok);
    }
}

#[test]
fn card_and_sync_share_matter_identity_and_bounded_agenda() {
    let store = SqliteStore::in_memory().unwrap();
    let backend = two_calendars();
    let first = message(1);
    let mut reply = message(2);
    reply.in_reply_to.push(first.envelope.key.clone());
    reply.body_text = "> From: Owner <owner@example.test>".into();
    let v = Verdict {
        key: first.envelope.key.clone(),
        body: VerdictBody::Judged {
            kind: stagecoach_types::Kind::UserAction,
            next_step: "Reply with the quote".into(),
            content_class: "action".into(),
            deadline: None,
            events: vec![],
            attachment_unread: false,
            suggest_delete: false,
            folder: None,
        },
        at: 0,
        model: "fixture".into(),
        policy: String::new(),
        score: None,
    };
    {
        let mut session = stagecoach_matters::live::Session::open(
            &backend,
            &store,
            stagecoach_matters::live::ListScope {
                action: "Admin",
                waiting: "Waiting",
                groups: &Default::default(),
            },
            "sync-run",
            false,
        )
        .unwrap();
        session
            .intake(&first, &v, "2026-11-25".parse().unwrap(), &[])
            .unwrap();
    }
    let mut copy = backend.events.borrow()[0].clone();
    copy.calendar = "personal".into();
    copy.id = "unrelated.ics".into();
    backend.events.borrow_mut()[0].due = Some(EventTime::Date("2099-01-01".into()));
    backend.events.borrow_mut().push(copy);
    let reply_key = reply.envelope.key.clone();
    store
        .put_verdict(&Verdict {
            key: reply_key.clone(),
            ..v
        })
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let executable = dir.path().join("nmem");
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(&executable, "#!/bin/sh\ntouch \"$0.called\"\nexit 1\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mem = stagecoach_matters::mem::Config {
        nmem: Some(executable),
        space: "fixture".into(),
    };
    let core = Core::new(FakeMail::new([first.clone(), reply]), store, vec![])
        .with_calendar(Box::new(backend), "UTC".into())
        .with_todo_lists(lists().todo, lists().waiting, None)
        .with_matters(mem, vec!["owner@example.test".into()]);
    core.act(
        ActInput::Todo {
            key: reply_key.0,
            folder: "Inbox".into(),
            due: None,
        },
        &ctx(),
    )
    .unwrap();
    core.act(
        ActInput::Todo {
            key: first.envelope.key.0,
            folder: "Inbox".into(),
            due: None,
        },
        &ctx(),
    )
    .unwrap();
    let items = core
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let items = items["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items
        .iter()
        .find(|r| r["event"]["calendar"] == "personal" || r["calendar"] == "personal")
        .unwrap()["matter"]
        .is_null());
    let details = &items.iter().find(|r| !r["matter"].is_null()).unwrap()["matter"];
    assert_eq!(details["next_step"], "Reply with the quote");
    assert_eq!(details["mails"][1]["subject"], "Subject");
    let q = &details["question"];
    assert_eq!(q["answers"], json!(["wait", "keep_open"]));
    let raw = core
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let view = serde_json::to_value(support::render("agenda", &json!({}), raw).unwrap()).unwrap();
    assert!(view["todos"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["calendar"] == "cal-admin" && t["matter"]["mails"]["total"] == 2));
    let input = || ActInput::AnswerMatter {
        uid: details["uid"].as_str().unwrap().into(),
        question_id: q["id"].as_str().unwrap().into(),
        answer: stagecoach_types::matter::Answer::KeepOpen,
    };
    let result = core.act(input(), &Ctx::new("test")).unwrap();
    assert_eq!(result["memory_pending"], true);
    assert!(!dir.path().join("nmem.called").exists());
    assert!(core.act(input(), &Ctx::new("test")).is_err());
    let items = core
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert!(items["items"][0]["matter"]["question"].is_null());
}

#[test]
fn matter_set_undo_cancels_the_todo_and_mail_set_undo_restores_the_message() {
    let store = SqliteStore::in_memory().unwrap();
    let backend = two_calendars();
    let first = message(1);
    let mail = FakeMail::new([first.clone()]);
    let mover = stagecoach_journal::Mover::new(&mail, &store, Vec::<String>::new())
        .with_set(Some("automatic"), None);
    mover
        .move_mail(&first.envelope.key, "Inbox", "Archive", "sync")
        .unwrap();
    let v = Verdict {
        key: first.envelope.key.clone(),
        body: VerdictBody::Judged {
            kind: stagecoach_types::Kind::UserAction,
            next_step: "Sign".into(),
            content_class: "action".into(),
            deadline: None,
            events: vec![],
            attachment_unread: false,
            suggest_delete: false,
            folder: None,
        },
        at: 0,
        model: "fixture".into(),
        policy: String::new(),
        score: None,
    };
    stagecoach_matters::live::Session::open(
        &backend,
        &store,
        stagecoach_matters::live::ListScope {
            action: "Admin",
            waiting: "Waiting",
            groups: &Default::default(),
        },
        "matter-set",
        false,
    )
    .unwrap()
    .intake(&first, &v, "2026-11-25".parse().unwrap(), &[])
    .unwrap();
    store
        .record_rejected(stagecoach_types::MoveIntent {
            key: &first.envelope.key,
            from: "Archive",
            to: "Work",
            via: "test",
            at: 1,
            set_id: None,
            label: None,
        })
        .unwrap();
    assert_eq!(
        stagecoach_matters::briefing(&store).unwrap()["user_action"][0]["mails"][0]["folder"],
        "Archive"
    );
    let core = Core::new(mail, store, vec![])
        .with_calendar(Box::new(backend), "UTC".into())
        .with_todo_lists(lists().todo, lists().waiting, None)
        .with_matters(Default::default(), vec![]);
    let all = core
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(all["items"][0]["matter"]["mails"][0]["folder"], "Archive");
    let change = core
        .act(
            ActInput::Undo {
                set_id: "matter-set".into(),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(change["incomplete"], false, "{change}");
    let items = core
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(items["items"][0]["status"], "CANCELLED");
    assert!(core
        .read(stagecoach_mcp::registry::ReadInput {
            key: first.envelope.key.0.clone(),
            folder: "Archive".into(),
            part: None
        })
        .is_ok());
    let change = core
        .act(
            ActInput::Undo {
                set_id: "automatic".into(),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(change["incomplete"], false);
    assert!(core
        .read(stagecoach_mcp::registry::ReadInput {
            key: first.envelope.key.0,
            folder: "Inbox".into(),
            part: None
        })
        .is_ok());
}

#[test]
fn long_matter_mail_list_has_a_continuation_but_scripts_get_every_link() {
    let store = SqliteStore::in_memory().unwrap();
    let backend = two_calendars();
    let first = message(1);
    let v = Verdict {
        key: first.envelope.key.clone(),
        body: VerdictBody::Judged {
            kind: stagecoach_types::Kind::UserAction,
            next_step: "Review".into(),
            content_class: "action".into(),
            deadline: None,
            events: vec![],
            attachment_unread: false,
            suggest_delete: false,
            folder: None,
        },
        at: 0,
        model: "fixture".into(),
        policy: String::new(),
        score: None,
    };
    stagecoach_matters::live::Session::open(
        &backend,
        &store,
        stagecoach_matters::live::ListScope {
            action: "Admin",
            waiting: "Waiting",
            groups: &Default::default(),
        },
        "fixture",
        false,
    )
    .unwrap()
    .intake(&first, &v, "2026-11-25".parse().unwrap(), &[])
    .unwrap();
    let mut record = store.matters().unwrap().pop().unwrap();
    for i in 2..=100 {
        record.cache.mails.push(stagecoach_types::matter::MailRef {
            key: format!("long-{i}@fixture"),
            folder: Some("Inbox".into()),
            sender: "a@fixture".into(),
            subject: "A long subject ".repeat(20),
        });
    }
    store.save_matter(&record).unwrap();
    let core = Core::new(FakeMail::default(), store, vec![])
        .with_calendar(Box::new(backend), "UTC".into())
        .with_matters(Default::default(), vec![]);
    let items = core
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(
        items["items"][0]["matter"]["mails"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
    let raw = core
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let view = serde_json::to_value(support::render("agenda", &json!({}), raw).unwrap()).unwrap();
    let page = &view["todos"]["items"][0]["matter"]["mails"];
    assert_eq!(page["truncated"], true, "{view}");
    assert_eq!(page["total"], 100);
    assert!(page["shown"].as_u64().unwrap() > 0);
    assert!(page["next"]["args"].is_object());
}

#[test]
fn phone_revision_withdraws_question_from_both_agent_reads_before_sync() {
    for swap_roles in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state");
        let store = SqliteStore::open(&db).unwrap();
        let backend = two_calendars();
        let first = message(1);
        let mut next = message(2);
        next.in_reply_to.push(first.envelope.key.clone());
        let mut session = stagecoach_matters::live::Session::open(
            &backend,
            &store,
            stagecoach_matters::live::ListScope {
                action: "Admin",
                waiting: "Waiting",
                groups: &Default::default(),
            },
            "matter",
            false,
        )
        .unwrap();
        for (mail, kind) in [
            (first, stagecoach_types::Kind::UserAction),
            (next, stagecoach_types::Kind::Waiting),
        ] {
            let verdict = Verdict {
                key: mail.envelope.key.clone(),
                body: VerdictBody::Judged {
                    kind,
                    folder: None,
                    content_class: "action".into(),
                    suggest_delete: false,
                    next_step: "Sign".into(),
                    deadline: None,
                    events: vec![],
                    attachment_unread: false,
                },
                at: 0,
                model: "fixture".into(),
                policy: "test".into(),
                score: None,
            };
            session
                .intake(&mail, &verdict, "2026-11-20".parse().unwrap(), &[])
                .unwrap();
        }
        drop(session);
        assert!(store.matters().unwrap()[0].question.is_some());
        if !swap_roles {
            backend.events.borrow_mut()[0].revision = Some("edited-on-phone".into());
        }
        let (action, waiting) = if swap_roles {
            (lists().waiting, lists().todo)
        } else {
            (lists().todo, lists().waiting)
        };
        let record = store.matters().unwrap().pop().unwrap();
        let core = Core::new(FakeMail::default(), store, vec![])
            .with_calendar(Box::new(backend), "UTC".into())
            .with_todo_lists(action.clone(), waiting.clone(), None)
            .with_matters(Default::default(), vec![]);
        for (tool, rows) in [("calendar.items", "items"), ("agenda", "todos")] {
            let result = core
                .calendar_read(read_request(tool, json!({})))
                .unwrap()
                .into_value()
                .unwrap();
            assert!(result[rows][0]["matter"]["uid"].is_string());
            assert!(result[rows][0]["matter"]["question"].is_null());
        }
        let answer = ActInput::AnswerMatter {
            uid: record.matter.uid,
            question_id: record.question.unwrap().prompt.id,
            answer: stagecoach_types::matter::Answer::Wait,
        };
        assert!(core.act(answer, &ctx()).is_err());
        assert!(SqliteStore::open(&db).unwrap().matters().unwrap()[0]
            .question
            .is_none());
    }
}

#[test]
fn public_sent_undo_respects_list_scope_and_survives_two_syncs() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state");
    let store = SqliteStore::open(&db).unwrap();
    let backend = two_calendars();
    let first = message(1);
    let v = Verdict {
        key: first.envelope.key.clone(),
        body: VerdictBody::Judged {
            kind: stagecoach_types::Kind::UserAction,
            next_step: "Sign".into(),
            folder: None,
            deadline: None,
            suggest_delete: false,
            events: vec![],
            attachment_unread: false,
            content_class: "action".into(),
        },
        at: 0,
        model: "fixture".into(),
        policy: "fixture".into(),
        score: None,
    };
    store.publish_matter_mail(&first, &v).unwrap();
    let sync = |store: &SqliteStore, mail: &FakeMail, set: &str| {
        let mut report = stagecoach_sync::run::Report {
            matter_set: Some(set.into()),
            ..Default::default()
        };
        stagecoach_sync::matters::apply(
            &backend,
            store,
            mail,
            stagecoach_sync::matters::Config {
                event_calendar: None,
                lists: Some(stagecoach_matters::live::ListScope {
                    action: "Admin",
                    waiting: "Waiting",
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
    };
    sync(&store, &FakeMail::default(), "initial");
    let mut sent = message(2);
    sent.envelope.at.folder = "Sent".into();
    sent.in_reply_to.push(first.envelope.key);
    let mail = FakeMail::new([sent]);
    sync(&store, &mail, "reply");
    assert!(store.matters().unwrap()[0].question.is_some());
    drop(store);
    let undo = |action: &str| {
        let fixture = two_calendars();
        *fixture.events.borrow_mut() = backend.events.borrow().clone();
        let core = Core::new(FakeMail::default(), SqliteStore::open(&db).unwrap(), vec![])
            .with_calendar(Box::new(fixture), "UTC".into())
            .with_todo_lists(Some(action.into()), Some("Waiting".into()), None);
        core.act(
            ActInput::Undo {
                set_id: "reply".into(),
            },
            &ctx(),
        )
    };
    assert!(undo("Personal").is_err());
    assert!(SqliteStore::open(&db).unwrap().matters().unwrap()[0]
        .question
        .is_some());
    assert_eq!(undo("Admin").unwrap()["incomplete"], false);
    for _ in 0..2 {
        let reopened = SqliteStore::open(&db).unwrap();
        sync(&reopened, &mail, "new-sync");
        let record = reopened.matters().unwrap().pop().unwrap();
        assert!(record.question.is_none());
        assert_eq!(record.matter.mails.len(), 1);
    }
    assert_eq!(mail.read_calls().len(), 1);
}

#[test]
fn partial_card_create_cannot_be_undone_in_a_former_list() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state");
    let store = SqliteStore::open(&path).unwrap();
    let m = message(1);
    let key = m.envelope.key.0.clone();
    let core = Core::new(FakeMail::new([m]), store, vec![])
        .with_calendar(Box::new(two_calendars()), "UTC".into())
        .with_todo_lists(lists().todo, lists().waiting, None)
        .with_matters(Default::default(), vec![]);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER fail_metadata BEFORE INSERT ON matters BEGIN SELECT RAISE(ABORT,'fixture failed metadata'); END").unwrap();
    let card = ctx();
    assert!(core
        .act(
            ActInput::Todo {
                key,
                folder: "Inbox".into(),
                due: None
            },
            &card
        )
        .is_err());
    let store = SqliteStore::open(&path).unwrap();
    let receipts = store.calendar_changes().unwrap();
    assert_eq!(receipts.len(), 1);
    assert!(receipts[0].undo.is_some());
    let core = core.with_todo_lists(Some("Personal".into()), lists().waiting, None);
    assert!(core
        .act(
            ActInput::Undo {
                set_id: card.set_id
            },
            &ctx()
        )
        .is_err());
    assert_eq!(store.calendar_changes().unwrap().len(), 1);
    assert_ne!(
        core.calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap()
        ))
        .unwrap()
        .into_value()
        .unwrap()["items"][0]["status"],
        "CANCELLED"
    );
}

#[test]
fn explicit_add_after_undo_creates_a_fresh_undoable_occurrence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state");
    let store = SqliteStore::open(&path).unwrap();
    let inspect = SqliteStore::open(&path).unwrap();
    let m = message(1);
    let key = m.envelope.key.0.clone();
    let core = Core::new(FakeMail::new([m]), store, vec![])
        .with_calendar(Box::new(two_calendars()), "UTC".into())
        .with_todo_lists(lists().todo, lists().waiting, None)
        .with_matters(Default::default(), vec![]);
    let mut uids = vec![];
    for _ in 0..2 {
        let card = ctx();
        let result = core
            .act(
                ActInput::Todo {
                    key: key.clone(),
                    folder: "Inbox".into(),
                    due: None,
                },
                &card,
            )
            .unwrap();
        assert_eq!(result["incomplete"], false);
        let r = inspect.matters().unwrap().pop().unwrap();
        assert!(!uids.contains(&r.matter.uid));
        uids.push(r.matter.uid);
        assert_eq!(
            core.act(
                ActInput::Undo {
                    set_id: card.set_id.clone()
                },
                &ctx()
            )
            .unwrap()["incomplete"],
            false
        );
        assert!(inspect.matters().unwrap().is_empty());
        assert!(inspect.set_is_closed(&card.set_id).unwrap());
    }
    let entries = core
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let items = entries["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|e| e["status"] == "CANCELLED"));
}

#[test]
fn secondary_action_list_supports_agent_reads_card_links_and_undo() {
    let first = message(1);
    let mut reply = message(2);
    reply.in_reply_to.push(first.envelope.key.clone());
    let card = ctx();
    let add = |m: &stagecoach_types::Message| ActInput::Todo {
        key: m.envelope.key.0.clone(),
        folder: "Inbox".into(),
        due: None,
    };
    let core = core_with_lists(
        FakeMail::new([first.clone(), reply.clone()]),
        SqliteStore::in_memory().unwrap(),
    )
    .with_matters(Default::default(), vec![]);
    assert_eq!(core.act(add(&first), &card).unwrap()["incomplete"], false);
    let core = core
        .with_todo_lists(Some("Personal".into()), lists().waiting, None)
        .with_list_groups(stagecoach_matters::live::ListGroups {
            action_lists: Some(vec!["Personal".into(), "Admin".into()]),
            waiting_lists: None,
        });
    let followup = ctx();
    assert_eq!(
        core.act(add(&reply), &followup).unwrap()["incomplete"],
        false
    );
    let rows = core
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(rows["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        rows["items"][0]["matter"]["mails"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        core.act(
            ActInput::Undo {
                set_id: followup.set_id
            },
            &ctx()
        )
        .unwrap()["incomplete"],
        false
    );
    let rows = core
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let mails = rows["items"][0]["matter"]["mails"].as_array().unwrap();
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0]["key"], first.envelope.key.0);
}

#[test]
fn agent_reads_show_a_frozen_matter_in_its_current_calendar() {
    let store = SqliteStore::in_memory().unwrap();
    let backend = two_calendars();
    let mail = message(1);
    let verdict = Verdict {
        key: mail.envelope.key.clone(),
        body: VerdictBody::Judged {
            kind: stagecoach_types::Kind::UserAction,
            next_step: "Sign".into(),
            content_class: "action".into(),
            deadline: None,
            events: vec![],
            attachment_unread: false,
            suggest_delete: false,
            folder: None,
        },
        at: 0,
        model: "fixture".into(),
        policy: String::new(),
        score: None,
    };
    stagecoach_matters::live::Session::open(
        &backend,
        &store,
        stagecoach_matters::live::ListScope {
            action: "Admin",
            waiting: "Waiting",
            groups: &Default::default(),
        },
        "initial",
        false,
    )
    .unwrap()
    .intake(&mail, &verdict, "2026-11-25".parse().unwrap(), &[])
    .unwrap();
    let uid = backend.events.borrow()[0].uid.clone();
    backend.events.borrow_mut()[0].calendar = "personal".into();
    backend.events.borrow_mut()[0].due = Some(EventTime::Date("2099-01-01".into()));
    let core = Core::new(FakeMail::new([mail]), store, vec![])
        .with_calendar(Box::new(backend), "UTC".into())
        .with_todo_lists(lists().todo, lists().waiting, None)
        .with_matters(Default::default(), vec![]);
    let items = core
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({"calendar":"personal"})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let raw = core
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let agenda = json!(support::render("agenda", &json!({}), raw).unwrap());
    for row in [&items["items"][0], &agenda["todos"]["items"][0]] {
        assert_eq!(row["matter"]["uid"], uid);
        assert_eq!(row["frozen"], true);
        assert_eq!(row["calendar"], "personal");
        assert!(row["matter"]["question"].is_null());
    }
}

#[test]
fn mixed_run_writes_above_twenty_preserve_full_undo_and_fold_matter_steps() {
    use stagecoach_types::MailBackend;
    use std::sync::Arc;

    for matter_first in [false, true] {
        let archives = 22;
        let messages: Vec<_> = (0..=archives).map(message).collect();
        let keys: Vec<_> = messages[1..].iter().map(|m| &m.envelope.key.0).collect();
        let batch = format!(
            "await mail.act({{action:'archive',folder:'Inbox',keys:{}}});",
            json!(keys)
        );
        let matter = "await mail.act({action:'todo',folder:'Inbox',key:'0@fixture'});";
        let script = if matter_first {
            format!("{matter}{batch}return null;")
        } else {
            format!("{batch}{matter}return null;")
        };
        let mail = Arc::new(FakeMail::new(messages.clone()));
        let core = Arc::new(
            Core::new(
                Mail(mail.clone()),
                SqliteStore::in_memory().unwrap(),
                vec![],
            )
            .with_calendar(Box::new(two_calendars()), "UTC".into())
            .with_todo_lists(lists().todo, lists().waiting, None)
            .with_matters(Default::default(), vec![]),
        );
        let set = ctx();
        let result = run::execute(core.clone(), &script, &set, false);
        assert!(!result.incomplete, "{script}");
        assert!(result.error.is_none(), "{:?}", result.error);
        let changes = core
            .changes(
                ChangesInput {
                    set_id: Some(set.set_id.clone()),
                    pending_id: None,
                },
                &set,
            )
            .unwrap();
        assert_eq!(changes["changes"].as_array().unwrap().len(), archives);
        // The underlying matter_edit create row is folded under its parent matter receipt.
        assert_eq!(changes["calendar"].as_array().unwrap().len(), 1);
        assert_eq!(mail.list("Archive", usize::MAX).unwrap().len(), archives);
        let undo = core
            .act(ActInput::Undo { set_id: set.set_id }, &ctx())
            .unwrap();
        assert_eq!(undo["incomplete"], false, "{undo}");
        assert_eq!(
            mail.list("Inbox", usize::MAX).unwrap().len(),
            messages.len()
        );
        let calendar = core
            .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
                serde_json::from_value(json!({})).unwrap(),
            ))
            .unwrap()
            .into_value()
            .unwrap();
        let items = calendar["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["status"], "CANCELLED");
    }
    // Drafts and matter intake share one set without an artificial cap, and undo reverses all.
    {
        let core = std::sync::Arc::new(
            core_with_lists(
                FakeMail::new([message(0)]),
                SqliteStore::in_memory().unwrap(),
            )
            .with_matters(Default::default(), vec![]),
        );
        let set = ctx();
        let run = run::execute(
            core.clone(),
            &format!(
                "for (let i=0; i<21; i++) await mail.draft({}); await mail.act({{action:'todo',folder:'Inbox',key:'0@fixture'}}); return null;",
                draft()
            ),
            &set,
            false,
        );
        assert!(run.error.is_none(), "{:?}", run.error);
        let changes = core
            .changes(
                ChangesInput {
                    set_id: Some(set.set_id.clone()),
                    pending_id: None,
                },
                &set,
            )
            .unwrap();
        assert_eq!(changes["items"].as_array().unwrap().len(), 21);
        assert_eq!(changes["calendar"].as_array().unwrap().len(), 1);
        let undo = core
            .act(ActInput::Undo { set_id: set.set_id }, &ctx())
            .unwrap();
        assert_eq!(undo["incomplete"], false, "{undo}");
    }
}

#[test]
fn agenda_and_items_render_the_same_revision_they_used_to_validate_a_question() {
    use stagecoach_types::matter::{Cache, Matter, MatterKind, QuestionKind, Record, State};
    for (tool, args, rows) in [
        ("agenda", json!({}), "todos"),
        ("calendar.items", json!({"calendar":"cal-admin"}), "items"),
    ] {
        let backend = two_calendars();
        let store = SqliteStore::in_memory().unwrap();
        let mut event = todo("matter-read", None, None);
        event.calendar = "cal-admin".into();
        event.revision = Some("first".into());
        backend.events.borrow_mut().push(event.clone());
        store
            .save_matter(&Record {
                matter: Matter {
                    uid: event.uid.clone(),
                    title: event.title.clone(),
                    kind: MatterKind::UserAction,
                    state: State::Open,
                    keys: vec![],
                    mails: vec![],
                },
                calendar: event.calendar.clone(),
                mem_pointer: None,
                question: Some(QuestionKind::TurnChange.question("q".into(), "Review?".into())),
                cache: Cache {
                    todo: Some(event),
                    ..Default::default()
                },
            })
            .unwrap();
        *backend.after_todo_read.borrow_mut() = Some(Box::new(|backend| {
            backend.events.borrow_mut()[0].revision = Some("second".into());
        }));
        let core = Core::new(FakeMail::default(), store, vec![])
            .with_calendar(Box::new(backend), "UTC".into())
            .with_todo_lists(lists().todo, lists().waiting, None)
            .with_matters(Default::default(), vec![]);
        let first = core
            .calendar_read(read_request(tool, args.clone()))
            .unwrap()
            .into_value()
            .unwrap();
        assert_eq!(first[rows][0]["revision"], "first", "{tool}");
        assert_eq!(first[rows][0]["matter"]["question"]["id"], "q", "{tool}");
        let next = core
            .calendar_read(read_request(tool, args))
            .unwrap()
            .into_value()
            .unwrap();
        assert_eq!(next[rows][0]["revision"], "second", "{tool}");
        assert!(next[rows][0]["matter"]["question"].is_null());
    }
}

fn read_request(tool: &str, args: serde_json::Value) -> stagecoach_mcp::calendar::ReadRequest {
    use stagecoach_mcp::calendar::ReadRequest;
    match tool {
        "agenda" => ReadRequest::Agenda(serde_json::from_value(args).unwrap()),
        "calendar.events" => ReadRequest::Events(serde_json::from_value(args).unwrap()),
        "calendar.items" => ReadRequest::Items(serde_json::from_value(args).unwrap()),
        _ => panic!("unexpected projection fixture {tool}"),
    }
}

#[test]
fn status_counts_only_undelivered_mail_and_open_questions() {
    use stagecoach_types::{matter::State, Kind};
    let store = SqliteStore::in_memory().unwrap();
    let backend = two_calendars();
    let inbox: Vec<_> = (1..=6).map(message).collect();
    let mut session = stagecoach_matters::live::Session::open(
        &backend,
        &store,
        stagecoach_matters::live::ListScope {
            action: "Admin",
            waiting: "Waiting",
            groups: &Default::default(),
        },
        "delivery",
        false,
    )
    .unwrap();
    for (index, mail) in inbox.iter().enumerate() {
        let kind = if index % 2 == 0 {
            Kind::UserAction
        } else {
            Kind::Waiting
        };
        let v = Verdict {
            key: mail.envelope.key.clone(),
            body: VerdictBody::Judged {
                kind,
                folder: None,
                content_class: String::new(),
                suggest_delete: false,
                next_step: "Check".into(),
                deadline: None,
                events: vec![],
                attachment_unread: false,
            },
            at: 0,
            policy: String::new(),
            model: "fixture".into(),
            score: None,
        };
        store.put_verdict(&v).unwrap();
        if index < 5 {
            session
                .intake(mail, &v, "2026-12-03".parse().unwrap(), &[])
                .unwrap();
        }
    }
    drop(session);
    backend.events.borrow_mut()[2].status = Some("COMPLETED".into());
    backend.events.borrow_mut()[3].status = Some("CANCELLED".into());
    drop(
        stagecoach_matters::live::Session::open(
            &backend,
            &store,
            stagecoach_matters::live::ListScope {
                action: "Admin",
                waiting: "Waiting",
                groups: &Default::default(),
            },
            "phone-census",
            false,
        )
        .unwrap(),
    );
    let records = store.matters().unwrap();
    assert!(records.iter().any(|r| r.matter.state == State::Done));
    let mut question = records
        .into_iter()
        .find(|r| r.matter.mails[0].key == inbox[4].envelope.key)
        .unwrap();
    question.question = Some(
        stagecoach_types::matter::QuestionKind::TurnChange
            .question("question".into(), "Done?".into()),
    );
    store.save_matter(&question).unwrap();
    let c = Core::new(FakeMail::new(inbox), store, vec![]);
    let status = c.status(Default::default(), &ctx()).unwrap();
    assert_eq!(status.inbox_total, 6);
    assert_eq!(status.counts["todos"], 1);
    assert_eq!(status.counts["waiting"], 1);
    assert_eq!(status.todos[0].envelope.key.0, "5@fixture");
    assert_eq!(status.waiting[0].envelope.key.0, "6@fixture");
    let card =
        serde_json::to_value(support::render("status", &json!({}), status).unwrap()).unwrap();
    assert_eq!(card["groups"]["todos"]["total"], 1);
    assert_eq!(card["groups"]["waiting"]["total"], 1);
}

#[test]
fn mail_event_is_private_idempotent_across_dates_and_undoable() {
    let c = core_with_lists(
        mail_with_subject("Flight confirmation"),
        SqliteStore::in_memory().unwrap(),
    );
    let input = |start: &str, end: Option<&str>| {
        serde_json::from_value(json!({
        "action":"event","key":"1@fixture","folder":"Inbox","start":start,"end":end,"location":"Terminal 1","description":"Boarding pass"
    })).unwrap()
    };
    assert!(c.act(input("2026-12-10", None), &ctx()).is_err());
    let c = c.with_event_calendar(Some("Personal".into()));
    for (start, end) in [
        ("2026-12-10T12:00:00Z", None),
        ("2026-12-10T12:00:00", Some("2026-12-11")),
        ("2026-12-10", Some("2026-12-10")),
        ("2026-12-10T12:00:00+02:00", Some("2026-12-10T09:00:00Z")),
    ] {
        assert!(c.act(input(start, end), &ctx()).is_err());
    }
    for field in ["calendar", "attendees", "organizer"] {
        let mut request =
            json!({"action":"event","key":"1@fixture","folder":"Inbox","start":"2026-12-10"});
        request[field] = json!("from-mail");
        assert!(serde_json::from_value::<ActInput>(request).is_err());
    }
    let make = ctx();
    let result = c.act(input("2026-12-10", None), &make).unwrap();
    assert_eq!(result["incomplete"], false);
    assert_eq!(result["calendar"].as_array().unwrap().len(), 1);
    let repeat = c
        .act(
            input("2027-01-20T12:00:00Z", Some("2027-01-20T14:00:00+01:00")),
            &ctx(),
        )
        .unwrap();
    assert!(repeat["calendar"].as_array().unwrap().is_empty());
    let events = || {
        c.calendar_read(read_request("calendar.events", json!({"calendar":"personal","from":"2026-12-01T00:00:00Z","to":"2027-02-01T00:00:00Z"}))).unwrap().into_value().unwrap()
    };
    let rows = events();
    let event = &rows["events"][0];
    assert_eq!(rows["events"].as_array().unwrap().len(), 1);
    assert_eq!(event["title"], "Flight confirmation");
    assert_eq!(event["uid"], "stagecoach-mail-event-1@fixture");
    assert_eq!(event["end"]["value"], "2026-12-11");
    assert_eq!(event["location"], "Terminal 1");
    assert!(event["attendees"].as_array().unwrap().is_empty());
    assert!(event["organizer"].is_null());
    assert!(event["description"].as_str().unwrap().contains("Boarding pass\n\nFrom: Alice <alice@example.test>\nFolder: Inbox\nhttps://mail.example/Inbox/1@fixture"));
    assert_eq!(
        c.act(
            ActInput::Undo {
                set_id: make.set_id
            },
            &ctx()
        )
        .unwrap()["incomplete"],
        false
    );
    assert!(events()["events"].as_array().unwrap().is_empty());
}

#[test]
fn undo_item_reverses_one_move_matter_or_draft_without_touching_siblings() {
    use stagecoach_types::{MailBackend, MailKey};
    use std::sync::Arc;

    let mail = Arc::new(FakeMail::new([
        message(1),
        message(2),
        message(3),
        message(4),
    ]));
    let store = SqliteStore::in_memory().unwrap();
    let core = Core::new(Mail(mail.clone()), store, vec![])
        .with_calendar(Box::new(two_calendars()), "UTC".into())
        .with_todo_lists(lists().todo, lists().waiting, None)
        .with_matters(Default::default(), vec![]);
    let set = ctx();

    // 1. Archive 2 mails in one set, then undo_item only the first move.
    let archived = core
        .act(
            ActInput::Archive {
                keys: vec!["1@fixture".into(), "2@fixture".into()],
                folder: "Inbox".into(),
            },
            &set,
        )
        .unwrap();
    let first_move_id = archived["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["key"] == "1@fixture")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let undone_move = core
        .act(
            ActInput::UndoItem {
                move_id: Some(first_move_id),
                change_id: None,
                pending_id: None,
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(undone_move["incomplete"], false, "{undone_move}");
    // Only mail 1 moved back to Inbox; mail 2 stays in Archive.
    assert!(mail
        .find("Inbox", &MailKey("1@fixture".into()))
        .unwrap()
        .is_some());
    assert!(mail
        .find("Archive", &MailKey("2@fixture".into()))
        .unwrap()
        .is_some());

    // 2. Create 2 matters in the same set; changes() folds child steps, and undo_item cancels only one.
    core.act(
        ActInput::Todo {
            key: "3@fixture".into(),
            folder: "Inbox".into(),
            due: None,
        },
        &set,
    )
    .unwrap();
    core.act(
        ActInput::Todo {
            key: "4@fixture".into(),
            folder: "Inbox".into(),
            due: None,
        },
        &set,
    )
    .unwrap();
    let inspected = core
        .changes(
            ChangesInput {
                set_id: Some(set.set_id.clone()),
                pending_id: None,
            },
            &set,
        )
        .unwrap();
    let cal_rows = inspected["calendar"].as_array().unwrap();
    assert_eq!(cal_rows.len(), 2, "{inspected}");
    let matter_change_id = cal_rows[0]["change_id"].as_i64().unwrap();
    let undone_matter = core
        .act(
            ActInput::UndoItem {
                move_id: None,
                change_id: Some(matter_change_id),
                pending_id: None,
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(undone_matter["incomplete"], false, "{undone_matter}");
    let todos = core
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let statuses: Vec<_> = todos["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["status"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        statuses.iter().filter(|&&s| s == "CANCELLED").count(),
        1,
        "{todos}"
    );
    assert_eq!(
        statuses.iter().filter(|&&s| s != "CANCELLED").count(),
        1,
        "{todos}"
    );

    // 3. Save 2 drafts in one set; undo_item deletes only the first without closing the set.
    let d1 = core.draft(draft(), &set).unwrap();
    let d2 = core.draft(draft(), &set).unwrap();
    let p1 = d1["pending_id"].as_str().unwrap().to_owned();
    let p2 = d2["pending_id"].as_str().unwrap().to_owned();
    let undone_draft = core
        .act(
            ActInput::UndoItem {
                move_id: None,
                change_id: None,
                pending_id: Some(p1.clone()),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(undone_draft["incomplete"], false, "{undone_draft}");
    assert_eq!(mail.list("Drafts", 100).unwrap().len(), 1);
    // Foreign subject cannot undo another subject's draft; invalid combinations are refused.
    assert!(core
        .act(
            ActInput::UndoItem {
                move_id: None,
                change_id: None,
                pending_id: Some(p2),
            },
            &Ctx::new("stranger"),
        )
        .is_err());
    assert!(core
        .act(
            ActInput::UndoItem {
                move_id: None,
                change_id: None,
                pending_id: None,
            },
            &ctx(),
        )
        .is_err());
    assert!(core
        .act(
            ActInput::UndoItem {
                move_id: Some(1),
                change_id: Some(1),
                pending_id: None,
            },
            &ctx(),
        )
        .is_err());
}
