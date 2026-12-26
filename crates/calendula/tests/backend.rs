use serde_json::json;
use stagecoach_calendula::{time, Calendula, CommandOutput, CommandRunner, Config};
use stagecoach_types::calendar::*;
use std::{cell::RefCell, collections::VecDeque, io, path::Path, rc::Rc, time::Duration};

#[derive(Default, Clone)]
struct Runner {
    replies: Rc<RefCell<VecDeque<CommandOutput>>>,
    calls: Rc<RefCell<Vec<Vec<String>>>>,
}
impl Runner {
    fn reply(&self, value: serde_json::Value) {
        self.replies.borrow_mut().push_back(CommandOutput {
            success: true,
            stdout: serde_json::to_vec(&value).unwrap(),
            stderr: vec![],
        });
    }
}
impl CommandRunner for Runner {
    fn run(&self, _: &Path, args: &[String], _: Duration) -> io::Result<CommandOutput> {
        self.calls.borrow_mut().push(args.to_vec());
        let mut reply = self
            .replies
            .borrow_mut()
            .pop_front()
            .expect("unexpected command");
        if let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&reply.stdout) {
            if value["contents"] == "__last_written_source__" {
                let calls = self.calls.borrow();
                let write = calls
                    .iter()
                    .rev()
                    .find(|call| call.iter().any(|a| a == "create" || a == "update"))
                    .unwrap();
                value["contents"] = json!(write.last().unwrap());
                reply.stdout = serde_json::to_vec(&value).unwrap();
            }
        }
        Ok(reply)
    }
}
fn adapter() -> (Calendula<Runner>, Runner) {
    let runner = Runner::default();
    (
        Calendula::with_runner(
            Config {
                binary: "never-run-calendula".into(),
                account: Some("personal".into()),
                timezone: "Australia/Sydney".into(),
                timeout: Duration::from_secs(3),
            },
            runner.clone(),
        )
        .unwrap(),
        runner,
    )
}
fn row() -> serde_json::Value {
    serde_json::from_str(include_str!("fixtures/event-synthetic.json")).unwrap()
}
fn read(row: serde_json::Value) -> serde_json::Value {
    json!({"contents":"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nX-PRIVATE:preserved\r\nBEGIN:VEVENT\r\nUID:event-1\r\nSUMMARY:Meeting\\, hello\r\nDTSTART:20261115T010000Z\r\nDTEND:20261115T020000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n", "events":[row]})
}
const FROM: &str = "2026-11-15T00:00:00Z";
const TO: &str = "2026-11-16T00:00:00Z";

fn own_row() -> serde_json::Value {
    let mut value = row();
    value["attendees"] = json!([]);
    value
}
fn own(backend: &Calendula<Runner>, runner: &Runner) -> Event {
    runner.reply(read(own_row()));
    backend.get("cal", "object-1.ics").unwrap()
}
fn failed(runner: &Runner, message: &str) {
    runner.replies.borrow_mut().push_back(CommandOutput {
        success: false,
        stdout: serde_json::to_vec(
            &json!({"code":null,"error":"operation failed","sources":[message]}),
        )
        .unwrap(),
        stderr: vec![],
    });
}
fn write_read(row: serde_json::Value, confirmed: bool) -> serde_json::Value {
    let mut result = read(row);
    if confirmed {
        result["contents"] = json!(result["contents"].as_str().unwrap().replace(
            "END:VEVENT",
            "ATTENDEE;PARTSTAT=ACCEPTED:mailto:guest@example.test\r\nEND:VEVENT",
        ));
    }
    result
}

// Test-only authorization fixture; production confirmation has one MCP call site.
fn execute_confirmed(
    backend: &dyn stagecoach_types::calendar::CalendarBackend,
    store: &dyn stagecoach_types::Store,
    write: stagecoach_journal::calendar::Write,
) -> Result<stagecoach_types::calendar::CalendarChange, stagecoach_types::calendar::CalendarError> {
    stagecoach_journal::calendar::execute_locked(
        backend,
        &stagecoach_types::OpLockGuard::acquire(store)?,
        write,
        stagecoach_journal::calendar::WriteIntent::Confirmed { set_id: "fixture" },
    )
}

fn new_todo() -> Event {
    Event {
        id: String::new(),
        uid: "todo-write".into(),
        recurrence_id: None,
        recurring: false,
        component: stagecoach_types::calendar::Component::Todo,
        timezone: None,
        organizer: None,
        sequence: 0,
        status: None,
        transparency: None,
        calendar: "cal".into(),
        title: "Write path".into(),
        start: None,
        end: None,
        due: Some(EventTime::Date("2026-11-20".into())),
        completed: None,
        priority: None,
        location: None,
        description: None,
        attendees: vec![],
        recurrence: None,
        revision: None,
        source: None,
        busy: false,
    }
}

#[test]
fn structured_read_preserves_source_revision_attendees_and_uid_and_rejects_legacy_shapes() {
    let (backend, runner) = adapter();
    let output = read(row());
    runner.reply(output.clone());
    let event = backend.get("cal;literal", "object-1.ics").unwrap();
    assert_eq!(event.id, "object-1.ics");
    assert_eq!(event.uid, "event-1");
    assert_eq!(event.title, "Meeting, hello");
    assert_eq!(event.description.as_deref(), Some("First\nSecond"));
    assert_eq!(event.attendees[0].address, "mailto:guest@example.test");
    assert_eq!(event.attendees[0].status.as_deref(), Some("ACCEPTED"));
    assert_eq!(event.source.as_deref(), output["contents"].as_str());
    assert_eq!(event.revision.as_deref(), Some("\"revision-1\""));
    assert!(serde_json::to_value(&event)
        .unwrap()
        .get("source")
        .is_none());
    assert!(runner.calls.borrow()[0].contains(&"--calendar=cal;literal".into()));
    // The pre-item read shape, and an object holding several components, are errors
    // for the single-item API: the latter is only readable through get_object.
    runner.reply(json!({"message":"old raw calendar"}));
    assert!(backend.get("cal", "object-1.ics").is_err());
    runner.reply(json!({"contents":"private", "events":[row(),row()]}));
    assert!(backend.get("cal", "object-1.ics").is_err());
}
#[test]
fn ranges_use_structured_rows_without_per_event_processes_and_skip_todo_only_lists() {
    let (backend, runner) = adapter();
    runner.reply(json!({"calendars":[{"id":"cal","name":"Calendar"}]}));
    let mut transparent = row();
    transparent["id"] = json!("object-2.ics");
    transparent["uid"] = json!("event-2");
    transparent["transparency"] = json!("TRANSPARENT");
    runner.reply(json!({"events":[row(),transparent],"nextPage":null}));
    let busy = backend
        .free_busy("2026-11-15T01:30:00Z", "2026-11-15T03:00:00Z")
        .unwrap();
    assert_eq!(
        busy,
        vec![BusyInterval {
            start: "2026-11-15T01:30:00+00:00".into(),
            end: "2026-11-15T02:00:00+00:00".into()
        }]
    );
    assert_eq!(runner.calls.borrow().len(), 2);
    // The protocol-specific listing says which lists accept events: a to-do-only
    // list is never asked for events, an unrestricted one is read.
    let (backend, runner) = adapter();
    runner.reply(serde_json::from_str(include_str!("fixtures/caldav-calendars.json")).unwrap());
    runner.reply(json!({"events":[],"nextPage":null}));
    runner.reply(json!({"events":[],"nextPage":null}));
    assert!(backend.free_busy(FROM, TO).unwrap().is_empty());
    assert_eq!(runner.calls.borrow().len(), 3);
    assert!(runner.replies.borrow().is_empty());
}
#[test]
fn unsafe_writes_refuse_before_any_command() {
    // Proposed attendees or recurrence, a raw source hiding them, and an absent,
    // weak or wildcard revision: every guard refuses before a command is sent.
    for (attendees, recurring) in [(true, false), (false, true)] {
        let (backend, runner) = adapter();
        let mut r = row();
        if !attendees {
            r["attendees"] = json!([]);
        }
        r["recurring"] = json!(recurring);
        runner.reply(read(r));
        let event = backend.get("cal", "object-1.ics").unwrap();
        let calls = runner.calls.borrow().len();
        assert!(backend.create(&event, false).is_err());
        assert!(backend.update(&event, "\"revision-1\"", false).is_err());
        assert_eq!(runner.calls.borrow().len(), calls);
    }
    let (backend, runner) = adapter();
    let mut event = own(&backend, &runner);
    for line in [
        "ATTENDEE:mailto:hidden@example.test",
        "RRULE:FREQ=DAILY",
        "RECURRENCE-ID:20261115T010000Z",
    ] {
        event.source = Some(
            read(own_row())["contents"]
                .as_str()
                .unwrap()
                .replace("END:VEVENT", &format!("{line}\r\nEND:VEVENT")),
        );
        assert!(backend.create(&event, false).is_err(), "{line}");
    }
    for revision in [
        "",
        "*",
        "W/\"etag\"",
        "\"one\", \"two\"",
        "\"injected\r\n\"",
    ] {
        assert!(
            backend.update(&event, revision, false).is_err(),
            "{revision:?}"
        );
        assert!(
            backend
                .delete("cal", "object-1.ics", revision, false)
                .is_err(),
            "{revision:?}"
        );
    }
    assert_eq!(runner.calls.borrow().len(), 1);
}
#[test]
fn object_read_keeps_series_and_overrides_and_private_source() {
    let (backend, runner) = adapter();
    let mut master = own_row();
    master["recurring"] = json!(true);
    let mut occurrence = master.clone();
    occurrence["recurrenceId"] = json!("20261115T010000Z");
    runner.reply(json!({"contents":"private","events":[master,occurrence]}));
    let object = backend.get_object("cal", "object-1.ics").unwrap();
    assert_eq!(object.events.len(), 2);
    assert!(object.events[0].recurring);
    assert_eq!(
        object.events[1].recurrence_id.as_deref(),
        Some("20261115T010000Z")
    );
    assert!(!serde_json::to_string(&object).unwrap().contains("private"));
}

/// One adapter mutation, as the three call sites name them.
fn mutate(
    operation: &str,
    backend: &Calendula<Runner>,
    event: &Event,
) -> Result<CalendarMutation, CalendarError> {
    match operation {
        "create" => backend.create(event, false),
        "update" => backend.update(event, "\"revision-1\"", false),
        _ => backend.delete("cal", "object-1.ics", "\"revision-1\"", false),
    }
}
#[test]
fn adapter_mutations_map_server_outcomes_and_never_retry() {
    // Every operation against every server outcome. The preflight read precedes an
    // update or delete; a receipt with queued false is followed by a read-back whose
    // failure is uncertainty, never an application and never a retry.
    for operation in ["create", "update", "delete"] {
        // Applied: create adopts the receipt identity and reads the new revision;
        // update reads the written object back; delete verifies the object is gone.
        let (backend, runner) = adapter();
        let event = own(&backend, &runner);
        if operation != "create" {
            runner.reply(read(own_row()));
        }
        let mut relocated = own_row();
        relocated["id"] = json!("relocated.ics");
        relocated["etag"] = json!("\"new\"");
        if operation == "create" {
            runner.reply(json!({"id":"relocated.ics"}));
            runner.reply(read(relocated));
        } else {
            runner.reply(json!({"id":"object-1.ics","queued":false}));
            if operation == "delete" {
                failed(&runner, "WebDAV server returned HTTP 404");
            } else {
                runner.reply(read(own_row()));
            }
        }
        match (operation, mutate(operation, &backend, &event).unwrap()) {
            (
                "create",
                CalendarMutation::Applied {
                    object_id,
                    event: Some(event),
                },
            ) => {
                assert_eq!(object_id, "relocated.ics");
                assert_eq!(event.revision.as_deref(), Some("\"new\""));
                assert!(runner
                    .calls
                    .borrow()
                    .last()
                    .unwrap()
                    .contains(&"relocated.ics".into()));
            }
            ("update", CalendarMutation::Applied { event: Some(_), .. }) => {}
            ("delete", CalendarMutation::Applied { event: None, .. }) => {}
            other => panic!("{other:?}"),
        }
        assert!(runner.replies.borrow().is_empty());
        // A server precondition failure is a conflict: one command, no retry.
        let (backend, runner) = adapter();
        let event = own(&backend, &runner);
        if operation != "create" {
            runner.reply(read(own_row()));
        }
        failed(&runner, "WebDAV server returned HTTP 412: precondition");
        assert!(
            matches!(
                mutate(operation, &backend, &event),
                Err(CalendarError::Conflict(_))
            ),
            "{operation}"
        );
        assert!(runner.replies.borrow().is_empty());
        let calls = runner.calls.borrow();
        let last = calls.last().unwrap();
        assert!(last.contains(&"--calendar=cal".into()));
        if operation != "create" {
            assert!(last.contains(&"--if-match=\"revision-1\"".into()));
            assert!(last.contains(&"object-1.ics".into()));
        }
        drop(calls);
        // A queued receipt, or a failed read-back after a receipt, is uncertainty.
        for queued in [false, true] {
            let (backend, runner) = adapter();
            let event = own(&backend, &runner);
            if operation != "create" {
                runner.reply(read(own_row()));
            }
            runner.reply(json!({"id":"object-1.ics","queued":queued}));
            if !queued {
                failed(&runner, "private transport failure");
            }
            let result = mutate(operation, &backend, &event).unwrap();
            assert!(
                if queued {
                    matches!(result, CalendarMutation::Queued { .. })
                } else {
                    matches!(result, CalendarMutation::Unconfirmed { .. })
                },
                "{operation}"
            );
            assert!(runner.replies.borrow().is_empty());
        }
        // The preflight read finding attendees, recurrence or a new revision refuses
        // the update or delete after exactly that one read.
        if operation != "create" {
            for property in ["attendees", "recurring", "recurrenceId", "etag"] {
                let (backend, runner) = adapter();
                let event = own(&backend, &runner);
                let mut current = own_row();
                current[property] = match property {
                    "attendees" => row()["attendees"].clone(),
                    "recurring" => json!(true),
                    "recurrenceId" => json!("20261115T010000Z"),
                    _ => json!("\"changed\""),
                };
                runner.reply(read(current));
                assert!(
                    mutate(operation, &backend, &event).is_err(),
                    "{operation}/{property}"
                );
                assert_eq!(runner.calls.borrow().len(), 2);
            }
        }
    }
}

#[test]
fn todo_census_reads_the_raw_item_list_skips_other_components_and_unfolds_declarations() {
    let (backend, runner) = adapter();
    let vtodo = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:todo-1\r\nSUMMARY:Call the bank\r\nDUE;VALUE=DATE:20261120\r\nSTATUS:NEEDS-ACTION\r\nPRIORITY:5\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    let vevent = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:event-9\r\nDTSTART:20261115T010000Z\r\nDTEND:20261115T020000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    // The component kind comes from unfolded content: a folded `BEGIN:VTO\r\n DO` is
    // a to-do, a folded `BEGIN:VE\r\n VENT` is not.
    let folded_todo = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTO\r\n DO\r\nUID:folded-1\r\nSUMMARY:Call the dentist\r\nDUE;VALUE=DATE:20261120\r\nSTATUS:NEEDS-ACTION\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    let folded_event = "BEGIN:VCALENDAR\r\nBEGIN:VE\r\n VENT\r\nUID:e1\r\nDTSTART:20261115T010000Z\r\nDTEND:20261115T020000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    runner.reply(json!({
        "items": [
            {"id": "todo-1.ics", "calendarId": "cal", "etag": "\"t1\"", "contents": vtodo.as_bytes()},
            {"id": "event-9.ics", "calendarId": "cal", "etag": "\"e9\"", "contents": vevent.as_bytes()},
            {"id": "folded-1.ics", "calendarId": "cal", "etag": "\"f1\"", "contents": folded_todo.as_bytes()},
            {"id": "e1.ics", "calendarId": "cal", "etag": "\"e1\"", "contents": folded_event.as_bytes()},
        ],
        "nextPage": null
    }));
    let todos = backend.todos("cal").unwrap();
    let todos = &todos.todos;
    assert_eq!(todos.len(), 2, "only the VTODOs, folded or not, are to-dos");
    let plain = todos.iter().find(|t| t.uid == "todo-1").unwrap();
    assert_eq!(plain.title, "Call the bank");
    assert_eq!(plain.due, Some(EventTime::Date("2026-11-20".into())));
    assert_eq!(plain.status.as_deref(), Some("NEEDS-ACTION"));
    assert_eq!(plain.priority, Some(5));
    assert_eq!(plain.revision.as_deref(), Some("\"t1\""));
    let folded = todos.iter().find(|t| t.uid == "folded-1").unwrap();
    assert_eq!(folded.title, "Call the dentist");
    assert_eq!(folded.due, Some(EventTime::Date("2026-11-20".into())));
    assert!(todos
        .iter()
        .all(|t| t.component == stagecoach_types::calendar::Component::Todo));
    assert_eq!(runner.calls.borrow()[0][4], "item");
    assert_eq!(runner.calls.borrow()[0][5], "list");
    assert!(runner.calls.borrow()[0].contains(&"--page-size=0".into()));
    // A paged census is an error, never a silent truncation.
    runner.reply(json!({"items": [], "nextPage": "2"}));
    assert!(backend.todos("cal").is_err());

    // A large but complete census succeeds: ordinary historical calendar size must not
    // fail agenda (finding 6). 1,001 events and 1,200 to-dos all come back.
    let mut items: Vec<serde_json::Value> = (0..1001)
        .map(|n| {
            json!({"id": format!("event-{n}.ics"), "contents":
                format!("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:event-{n}\r\nDTSTART:20261115T010000Z\r\nDTEND:20261115T020000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n").as_bytes()})
        })
        .collect();
    items.extend((0..1200).map(|n| {
        json!({"id": format!("todo-{n}.ics"), "contents":
            format!("BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:todo-{n}\r\nEND:VTODO\r\nEND:VCALENDAR\r\n").as_bytes()})
    }));
    runner.reply(json!({"items": items, "nextPage": null}));
    let all = backend.todos("cal").unwrap();
    let all = &all.todos;
    assert_eq!(all.len(), 1200, "events are filtered out, every to-do kept");
    assert!(all
        .iter()
        .all(|t| t.component == stagecoach_types::calendar::Component::Todo));
}

#[test]
fn todo_create_readbacks_record_the_verified_object_or_keep_the_receipt() {
    use stagecoach_journal::calendar::{execute, Write};
    use stagecoach_types::Store;
    // What the read-backs answer after the receipt, and the mutation the durable
    // record keeps: verified on the third read, or uncertainty with the receipt.
    #[derive(Clone)]
    enum Step {
        Missing,
        Reply(serde_json::Value),
    }
    use Step::*;
    let mut no_revision = json!({"contents": "__last_written_source__"});
    no_revision["events"] = json!([]);
    for (readbacks, verified) in [
        (
            vec![
                Missing,
                Missing,
                Reply(json!({"contents": "__last_written_source__", "events": []})),
                Reply(json!({"contents": "__last_written_source__", "etag": "after"})),
            ],
            true,
        ),
        (
            vec![
                Missing,
                Reply(json!({"contents": "__last_written_source__", "events": []})),
                Reply(no_revision),
            ],
            false,
        ),
        (vec![Missing, Missing, Missing, Missing], false),
    ] {
        let (backend, runner) = adapter();
        let store = stagecoach_store::SqliteStore::in_memory().unwrap();
        runner.reply(json!({"id": "assigned.ics"}));
        for step in &readbacks {
            match step {
                Missing => failed(&runner, "WebDAV server returned HTTP 404"),
                Reply(reply) => runner.reply(reply.clone()),
            }
        }
        let change = execute(&backend, &store, Write::Create(new_todo())).unwrap();
        let saved = store.calendar_change(change.id).unwrap().unwrap();
        let reads = runner.calls.borrow();
        for call in &reads[1..] {
            assert_eq!(call[5..], ["read", "--calendar=cal", "--", "assigned.ics"]);
        }
        drop(reads);
        assert!(runner.replies.borrow().is_empty(), "verified={verified}");
        if verified {
            assert!(matches!(saved.mutation, Some(CalendarMutation::Applied {
                object_id, event: Some(read),
            }) if object_id == "assigned.ics" && read.revision.as_deref() == Some("after")));
            assert!(saved.undo.is_some());
        } else {
            assert_eq!(
                saved.mutation,
                Some(CalendarMutation::Unconfirmed {
                    object_id: Some("assigned.ics".into()),
                })
            );
            assert!(saved.undo.is_none());
        }
    }
}
#[test]
fn todo_writes_use_the_item_command_family_and_apply_a_z_spelled_completion() {
    let (backend, runner) = adapter();
    let mut todo = new_todo();
    // Create: receipt, then the read-back through `event read` (empty for a VTODO) and
    // `item read`, both echoing the exact source this process wrote.
    runner.reply(json!({"id": "todo-write.ics"}));
    runner.reply(json!({"contents": "__last_written_source__", "events": []}));
    runner.reply(json!({"contents": "__last_written_source__", "etag": "\"after\""}));
    match backend.create(&todo, false).unwrap() {
        CalendarMutation::Applied { object_id, event } => {
            assert_eq!(object_id, "todo-write.ics");
            assert_eq!(event.unwrap().revision.as_deref(), Some("\"after\""));
        }
        other => panic!("{other:?}"),
    }
    let create_call = runner.calls.borrow()[0].clone();
    assert!(create_call.contains(&"item".into()));
    assert!(create_call.contains(&"create".into()));
    assert!(create_call.last().unwrap().contains("BEGIN:VTODO"));
    // Complete: an update of status through `item update --if-match`. The preflight
    // reads the current object (event read then item read), the command replaces the
    // source, and the read-back confirms the whole written bytes.
    todo.id = "todo-write.ics".into();
    todo.status = Some("COMPLETED".into());
    todo.completed = Some("2026-11-19T22:00:00+00:00".into());
    // Preflight reads the current object at the revision being replaced...
    runner.reply(json!({"contents": "__last_written_source__", "events": []}));
    runner.reply(json!({"contents": "__last_written_source__", "etag": "\"after\""}));
    runner.reply(json!({"id": "todo-write.ics", "queued": false}));
    // ...then the read-back sees the new revision.
    runner.reply(json!({"contents": "__last_written_source__", "events": []}));
    runner.reply(json!({"contents": "__last_written_source__", "etag": "\"after2\""}));
    assert!(matches!(
        backend.update(&todo, "\"after\"", false).unwrap(),
        CalendarMutation::Applied { .. }
    ));
    let update_call = runner.calls.borrow()[5].clone();
    assert!(update_call.contains(&"item".into()));
    assert!(update_call.contains(&"update".into()));
    assert!(update_call.contains(&"--if-match=\"after\"".into()));
    // A delete request reads the live component and refuses before sending DELETE.
    runner.reply(json!({"contents": "__last_written_source__", "events": []}));
    runner.reply(json!({"contents": "__last_written_source__", "etag": "\"after2\""}));
    assert!(backend
        .delete("cal", "todo-write.ics", "\"after2\"", false)
        .is_err());
    assert!(!runner
        .calls
        .borrow()
        .iter()
        .any(|call| call.contains(&"delete".into())));
    assert!(runner.replies.borrow().is_empty());
    // Finding 1 (review probe): through the durable path, completing with the default
    // `Z` timestamp reads back as applied through the real serialization round trip,
    // not Unconfirmed, and the change offers undo.
    use stagecoach_journal::calendar::{execute, Write};
    use stagecoach_types::{calendar::Component, Store};
    let store = stagecoach_store::SqliteStore::in_memory().unwrap();
    let mut todo = new_todo();
    todo.uid = "todo-z".into();
    todo.title = "Z completion".into();
    todo.due = Some(EventTime::DateTime("2026-11-20T09:00:00+11:00".into()));
    runner.reply(json!({"id": "todo-z.ics"}));
    runner.reply(json!({"contents": "__last_written_source__", "events": []}));
    runner.reply(json!({"contents": "__last_written_source__", "etag": "\"r1\""}));
    let created = execute(&backend, &store, Write::Create(todo)).unwrap();
    let made = match created.mutation.as_ref().unwrap() {
        CalendarMutation::Applied { event: Some(e), .. } => e.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(made.component, Component::Todo);
    // Complete it with a `Z`-spelled timestamp, exactly as calendar.complete defaults.
    // The durable path reads the current object twice (intent preflight, then the
    // adapter's own conditional preflight), then the command and the read-back.
    let mut done = made.clone();
    done.status = Some("COMPLETED".into());
    done.completed = Some("2026-11-19T22:00:00Z".into());
    for _ in 0..2 {
        runner.reply(json!({"contents": "__last_written_source__", "events": []}));
        runner.reply(json!({"contents": "__last_written_source__", "etag": "\"r1\""}));
    }
    runner.reply(json!({"id": "todo-z.ics", "queued": false}));
    runner.reply(json!({"contents": "__last_written_source__", "events": []}));
    runner.reply(json!({"contents": "__last_written_source__", "etag": "\"r2\""}));
    let completed = execute(
        &backend,
        &store,
        Write::Update {
            event: done,
            revision: "\"r1\"".into(),
        },
    )
    .unwrap();
    assert!(
        matches!(completed.mutation, Some(CalendarMutation::Applied { .. })),
        "a normal completion must apply: {:?}",
        completed.mutation
    );
    let saved = store.calendar_change(completed.id).unwrap().unwrap();
    assert!(saved.undo.is_some(), "undo survives a normal completion");
    assert!(runner.replies.borrow().is_empty());
}
#[test]
fn a_recurring_todo_series_is_readable_in_any_component_order_but_not_writable() {
    // A master plus its RECURRENCE-ID overrides reads fine (agenda keeps working);
    // the master is the component without RECURRENCE-ID, not the first one; and the
    // write gate still refuses every mutation of the series.
    let master_first = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:series-1\r\nSUMMARY:Water the plants\r\nDUE;VALUE=DATE:20261121\r\nRRULE:FREQ=DAILY\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:series-1\r\nSUMMARY:Water the plants (late)\r\nRECURRENCE-ID:20261121T090000Z\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    let override_first = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:series-2\r\nSUMMARY:Late watering\r\nRECURRENCE-ID:20261121T080000Z\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:series-2\r\nSUMMARY:Water the plants\r\nDTSTART:20261120T080000Z\r\nRRULE:FREQ=DAILY\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    for (series, id, etag, late) in [
        (master_first, "series-1", "s1", "Water the plants (late)"),
        (override_first, "series-2", "s2", "Late watering"),
    ] {
        let (backend, runner) = adapter();
        runner.reply(json!({
            "items": [{"id": format!("{id}.ics"), "calendarId": "cal", "etag": format!("\"{etag}\""), "contents": series.as_bytes()}],
            "nextPage": null
        }));
        let todos = backend.todos("cal").unwrap();
        let todos = &todos.todos;
        assert_eq!(todos.len(), 1, "{id}");
        assert_eq!(todos[0].uid, id);
        assert_eq!(todos[0].title, "Water the plants");
        assert!(todos[0].recurring, "the series is marked read-only");
        // Reading the object directly gives the master first, then its overrides.
        runner.reply(json!({"contents": series, "events": []}));
        runner.reply(json!({"contents": series, "etag": format!("\"{etag}\"")}));
        let object = backend.get_object("cal", &format!("{id}.ics")).unwrap();
        assert_eq!(
            object.events.len(),
            2,
            "the shared contract carries every component"
        );
        assert!(object.events[0].recurring);
        assert_eq!(
            object.events[0].title, "Water the plants",
            "the master comes first"
        );
        assert_eq!(object.events[1].title, late);
        // Writes still refuse the multi-component object: each reads the current object
        // first (event read finds no VEVENT, item read returns the series), then refuses.
        runner.reply(json!({"contents": series, "events": []}));
        runner.reply(json!({"contents": series, "etag": format!("\"{etag}\"")}));
        runner.reply(json!({"contents": series, "events": []}));
        runner.reply(json!({"contents": series, "etag": format!("\"{etag}\"")}));
        assert!(backend
            .update(&todos[0], &format!("\"{etag}\""), false)
            .is_err());
        assert!(backend
            .delete("cal", &format!("{id}.ics"), &format!("\"{etag}\""), false)
            .is_err());
        assert!(backend.create(&todos[0], false).is_err());
    }
}

#[test]
fn recorded_calendar_and_empty_range_shapes() {
    let (backend, runner) = adapter();
    // The protocol-specific listing is preferred: it carries each calendar's accepted
    // component kinds, which the unified listing does not.
    runner.reply(serde_json::from_str(include_str!("fixtures/caldav-calendars.json")).unwrap());
    let calendars = backend.calendars().unwrap();
    assert_eq!(calendars.len(), 3);
    assert_eq!(calendars[0].timezone.as_deref(), Some("Australia/Sydney"));
    assert_eq!(calendars[0].name, "Test calendar");
    assert_eq!(calendars[0].components, Some(vec!["VEVENT".to_string()]));
    assert_eq!(calendars[1].components, Some(vec!["VTODO".to_string()]));
    // An empty component list is the server saying "no restriction": everything accepted.
    assert_eq!(calendars[2].components, Some(vec![]));
    assert!(calendars[2].accepts(stagecoach_types::calendar::Component::Event));
    assert!(calendars[2].accepts(stagecoach_types::calendar::Component::Todo));
    assert!(calendars[0].accepts(stagecoach_types::calendar::Component::Event));
    assert!(!calendars[0].accepts(stagecoach_types::calendar::Component::Todo));
    assert!(calendars[1].accepts(stagecoach_types::calendar::Component::Todo));
    assert!(!calendars[1].accepts(stagecoach_types::calendar::Component::Event));
    assert_eq!(runner.calls.borrow()[0][4..6], ["caldav", "list"]);
    runner.reply(serde_json::from_str(include_str!("fixtures/events-empty.json")).unwrap());
    assert!(backend.events("cal", FROM, TO).unwrap().is_empty());
    assert_eq!(
        runner.calls.borrow()[1],
        [
            "--json",
            "--log-level=off",
            "--backend=caldav",
            "--account=personal",
            "event",
            "list",
            "--calendar=cal",
            "--from=2026-11-14",
            "--to=2026-11-17"
        ]
    );
}

#[test]
fn the_unified_listing_still_answers_when_the_caldav_verb_does_not() {
    let (backend, runner) = adapter();
    runner.replies.borrow_mut().push_back(CommandOutput {
        success: false,
        stdout: b"private".to_vec(),
        stderr: b"private".to_vec(),
    });
    runner.reply(serde_json::from_str(include_str!("fixtures/calendars.json")).unwrap());
    let calendars = backend.calendars().unwrap();
    assert_eq!(calendars.len(), 1);
    // The unified listing carries no component kinds: nothing is filtered afterwards.
    assert_eq!(calendars[0].components, None);
    assert!(calendars[0].accepts(stagecoach_types::calendar::Component::Event));
    assert!(calendars[0].accepts(stagecoach_types::calendar::Component::Todo));
    assert_eq!(runner.calls.borrow()[1][4..6], ["calendar", "list"]);
}

#[test]
fn date_boundaries_preserve_dst() {
    let (backend, runner) = adapter();
    let mut r = row();
    r["allDay"] = json!(true);
    r["startsAt"] = json!("2026-10-04");
    r["endsAt"] = json!("2026-10-05");
    r["timeZone"] = json!(null);
    runner.reply(read(r));
    let event = backend.get("cal", "object-1.ics").unwrap();
    let (start, end) = time::event_bounds(&event, Some("Australia/Sydney")).unwrap();
    assert_eq!((end - start).num_hours(), 23);
}

#[test]
fn incomplete_or_ambiguous_time_semantics_are_errors() {
    let (backend, runner) = adapter();
    for (key, value) in [
        ("startsAt", json!(null)),
        ("endsAt", json!(null)),
        ("timeZone", json!(null)),
        ("zoneAssumed", json!(true)),
        ("startsAt", json!("2026-11-15T01:00:00")),
        ("endsAt", json!("2026-11-15T00:00:00Z")),
        ("uid", json!("")),
    ] {
        let mut r = row();
        r[key] = value;
        runner.reply(read(r));
        assert!(backend.get("cal", "object-1.ics").is_err(), "{key}");
    }
    runner.reply(read(row()));
    assert!(backend.get("cal", "other").is_err());
}

#[test]
fn recurrence_and_override_relations_are_visible() {
    let (backend, runner) = adapter();
    for recurrence_id in [json!(null), json!("20261115T010000Z")] {
        let mut r = row();
        r["recurring"] = json!(true);
        r["recurrenceId"] = recurrence_id;
        runner.reply(read(r.clone()));
        assert!(backend
            .get("cal", "object-1.ics")
            .unwrap()
            .recurrence
            .is_some());
        runner.reply(json!({"events":[r], "nextPage":null}));
        assert!(backend.events("cal", FROM, TO).unwrap()[0].recurring);
    }
}

#[test]
fn cancelled_events_do_not_reserve_time() {
    let (backend, runner) = adapter();
    let mut r = row();
    r["status"] = json!("CANCELLED");
    runner.reply(read(r));
    assert!(!backend.get("cal", "object-1.ics").unwrap().busy);
}

#[test]
fn invalid_input_oversize_incomplete_and_duplicate_census_fail() {
    let (backend, runner) = adapter();
    assert!(backend.events("cal", TO, FROM).is_err());
    assert!(backend.events("cal", "2026-11-15", TO).is_err());
    assert!(backend.get("", "event-1").is_err());
    assert!(runner.calls.borrow().is_empty());
    for output in [
        json!({"events":vec![row();1001],"nextPage":null}),
        json!({"events":[row()],"nextPage":"2"}),
        json!({"events":[row(),row()],"nextPage":null}),
    ] {
        runner.reply(output);
        assert!(backend.events("cal", FROM, TO).is_err());
    }
    assert_eq!(runner.calls.borrow().len(), 3);
}

#[test]
fn service_and_schema_errors_do_not_echo_process_output() {
    let (backend, runner) = adapter();
    // Both listings fail: the protocol-specific one, then the unified fallback.
    for _ in 0..2 {
        runner.replies.borrow_mut().push_back(CommandOutput {
            success: false,
            stdout: b"private".to_vec(),
            stderr: b"private".to_vec(),
        });
    }
    let error = backend.calendars().unwrap_err();
    assert!(matches!(error, CalendarError::Service(_)));
    assert!(!error.to_string().contains("private"));
    for _ in 0..2 {
        runner.reply(json!({"private":"wrong shape"}));
    }
    assert!(!backend
        .calendars()
        .unwrap_err()
        .to_string()
        .contains("private"));
}

#[test]
fn free_gaps_use_absolute_time_across_midnight_offsets_and_overlaps() {
    let busy = vec![
        BusyInterval {
            start: "2026-11-15T22:00:00Z".into(),
            end: "2026-11-16T00:30:00Z".into(),
        },
        BusyInterval {
            start: "2026-11-16T10:00:00+11:00".into(),
            end: "2026-11-16T12:00:00+11:00".into(),
        },
        BusyInterval {
            start: "2026-11-16T02:00:00Z".into(),
            end: "2026-11-16T02:30:00Z".into(),
        },
    ];
    let gaps = time::free_gaps(&busy, "2026-11-15T23:00:00Z", "2026-11-16T04:00:00Z").unwrap();
    assert_eq!(gaps.len(), 2);
    assert_eq!(gaps[0].start, "2026-11-16T12:00:00+11:00");
    assert_eq!(gaps[0].end, "2026-11-16T02:00:00+00:00");
    assert_eq!(gaps[1].start, "2026-11-16T02:30:00+00:00");
}

/// Half an hour is worth showing as free time; anything shorter is not a gap a person can use.
#[test]
fn free_gaps_start_at_half_an_hour() {
    let busy = |start: &str, end: &str| BusyInterval {
        start: start.into(),
        end: end.into(),
    };
    // 45 minutes before the first meeting counts; the 20 minutes between the two do not.
    let intervals = vec![
        busy("2026-11-16T01:00:00Z", "2026-11-16T02:00:00Z"),
        busy("2026-11-16T02:20:00Z", "2026-11-16T03:00:00Z"),
    ];
    let gaps = time::free_gaps(&intervals, "2026-11-16T00:15:00Z", "2026-11-16T03:20:00Z").unwrap();
    assert_eq!(
        (gaps[0].start.as_str(), gaps[0].end.as_str()),
        ("2026-11-16T00:15:00+00:00", "2026-11-16T01:00:00+00:00")
    );
    // The 20-minute tail after the last meeting is dropped too.
    assert_eq!(gaps.len(), 1, "{gaps:?}");
    // Exactly thirty minutes is a gap.
    let gaps = time::free_gaps(&[], "2026-11-16T00:00:00Z", "2026-11-16T00:30:00Z").unwrap();
    assert_eq!(gaps.len(), 1);
    // Twenty-nine minutes is not.
    let gaps = time::free_gaps(&[], "2026-11-16T00:00:00Z", "2026-11-16T00:29:00Z").unwrap();
    assert!(gaps.is_empty(), "{gaps:?}");
}

#[test]
fn changed_private_property_after_write_is_unconfirmed() {
    let (backend, runner) = adapter();
    let event = own(&backend, &runner);
    runner.reply(read(own_row()));
    runner.reply(json!({"id":"object-1.ics"}));
    let mut after = read(own_row());
    after["contents"] = json!(after["contents"]
        .as_str()
        .unwrap()
        .replace("X-PRIVATE:preserved", "X-PRIVATE:concurrent edit"));
    runner.reply(after);
    assert!(matches!(
        backend.update(&event, "\"revision-1\"", false).unwrap(),
        CalendarMutation::Unconfirmed { .. }
    ));
}

#[test]
fn source_edits_preserve_unknown_fields_and_alarms_and_escape_injected_lines() {
    let (backend, runner) = adapter();
    let mut event = own(&backend, &runner);
    let raw=event.source.as_ref().unwrap().replace("END:VEVENT","BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nDESCRIPTION:Original alarm\r\nEND:VALARM\r\nEND:VEVENT");
    event.title = "雪".repeat(60) + "\nATTENDEE:mailto:injected@example.test";
    let edited = stagecoach_calendula::source::render(&event, Some(&raw)).unwrap();
    assert!(edited.contains("X-PRIVATE:preserved"));
    assert!(edited.contains("DESCRIPTION:Original alarm"));
    assert!(!edited.contains("\r\nATTENDEE:"));
    assert!(edited.lines().all(|l| l.len() <= 75));
    stagecoach_calendula::source::validate(&edited, &event).unwrap();
}

#[test]
fn durable_writes_confirm_text_and_all_day_inputs_and_allow_followup() {
    use stagecoach_journal::calendar::{execute, Write};
    use stagecoach_types::Store;
    for confirmed in [false, true] {
        let execute = if confirmed {
            execute_confirmed
        } else {
            execute
        };
        for update in [false, true] {
            for field in [
                "description",
                "location",
                "crlf_description",
                "crlf_title",
                "crlf_location",
                "crlf_organizer",
                "all_day",
            ] {
                let (backend, runner) = adapter();
                let store = stagecoach_store::SqliteStore::in_memory().unwrap();
                let mut original = if confirmed { row() } else { own_row() };
                original[field] = json!("previous value");
                runner.reply(write_read(original.clone(), confirmed));
                let mut event = backend.get("cal", "object-1.ics").unwrap();
                if field == "description" {
                    event.description = Some(String::new());
                } else if field == "location" {
                    event.location = Some(String::new());
                } else if field == "crlf_description" {
                    event.description = Some("First\r\nSecond".into());
                } else if field == "crlf_title" {
                    event.title = "First\r\nSecond".into();
                } else if field == "crlf_location" {
                    event.location = Some("First\rSecond".into());
                } else if field == "crlf_organizer" {
                    event.organizer = Some(CalendarPerson {
                        address: "mailto:owner@example.test".into(),
                        name: Some("First\r\nSecond".into()),
                    });
                } else {
                    event.start = Some(EventTime::Date("2026-11-15".into()));
                    event.end = Some(EventTime::Date("2026-11-16".into()));
                    event.timezone = Some("Australia/Sydney".into());
                }
                if update {
                    runner.reply(write_read(original.clone(), confirmed));
                    runner.reply(write_read(original, confirmed));
                }
                runner.reply(json!({"id":"object-1.ics","queued":false}));
                let mut projected = if confirmed { row() } else { own_row() };
                match field {
                    "crlf_description" => projected["description"] = json!("First\nSecond"),
                    "crlf_title" => projected["summary"] = json!("First\nSecond"),
                    "crlf_location" => projected["location"] = json!("First\nSecond"),
                    "crlf_organizer" => {
                        projected["organizer"] =
                            json!({"email":"owner@example.test","name":"First\nSecond"})
                    }
                    "all_day" => {
                        projected["allDay"] = json!(true);
                        projected["startsAt"] = json!("2026-11-15");
                        projected["endsAt"] = json!("2026-11-16");
                        projected["timeZone"] = json!(null);
                    }
                    _ => projected[field] = json!(""),
                }
                projected["etag"] = json!("\"after\"");
                runner.reply(
                    json!({"contents":"__last_written_source__","events":[projected.clone()]}),
                );
                let write = if update {
                    Write::Update {
                        event,
                        revision: "\"revision-1\"".into(),
                    }
                } else {
                    Write::Create(event)
                };
                let change = execute(&backend, &store, write).unwrap();
                assert!(
                    matches!(change.mutation, Some(CalendarMutation::Applied { .. })),
                    "{field}, update={update}: {:?}",
                    change.mutation
                );
                let saved = store.calendar_change(change.id).unwrap().unwrap();
                assert_eq!(saved.undo.is_some(), !confirmed);
                let proposed = &saved.proposed.as_ref().unwrap().event;
                match field {
                    "crlf_description" => {
                        assert_eq!(proposed.description.as_deref(), Some("First\nSecond"))
                    }
                    "crlf_title" => assert_eq!(proposed.title, "First\nSecond"),
                    "crlf_organizer" => assert_eq!(
                        proposed.organizer.as_ref().unwrap().name.as_deref(),
                        Some("First\nSecond")
                    ),
                    "crlf_location" => {
                        assert_eq!(proposed.location.as_deref(), Some("First\nSecond"))
                    }
                    _ => {}
                }
                assert!(matches!(
                    saved.mutation,
                    Some(CalendarMutation::Applied { .. })
                ));
                for _ in 0..2 {
                    runner.reply(
                        json!({"contents":"__last_written_source__","events":[projected.clone()]}),
                    );
                }
                runner.reply(json!({"id":"object-1.ics","queued":false}));
                failed(&runner, "WebDAV server returned HTTP 404");
                let next = execute(
                    &backend,
                    &store,
                    Write::Delete {
                        calendar: "cal".into(),
                        id: "object-1.ics".into(),
                        revision: "\"after\"".into(),
                    },
                )
                .unwrap();
                assert!(matches!(
                    next.mutation,
                    Some(CalendarMutation::Applied { event: None, .. })
                ));
                assert!(runner.replies.borrow().is_empty());
            }
        }
    }
}

#[test]
fn unsupported_write_inputs_refuse_without_remote_mutation_or_calendar_block() {
    use stagecoach_journal::calendar::{execute, Write};
    use stagecoach_types::Store;
    for confirmed in [false, true] {
        let execute = if confirmed {
            execute_confirmed
        } else {
            execute
        };
        for update in [false, true] {
            for field in ["start", "end", "timezone", "missing_timezone"] {
                let (backend, runner) = adapter();
                let store = stagecoach_store::SqliteStore::in_memory().unwrap();
                let original_row = if confirmed { row() } else { own_row() };
                runner.reply(write_read(original_row.clone(), confirmed));
                let original = backend.get("cal", "object-1.ics").unwrap();
                let mut event = original.clone();
                match field {
                    "start" => {
                        event.start = Some(EventTime::DateTime("2026-11-15T01:00:00.500Z".into()))
                    }
                    "end" => {
                        event.end = Some(EventTime::DateTime("2026-11-15T02:00:00.500Z".into()))
                    }
                    _ => {
                        event.start = Some(EventTime::Date("2026-11-15".into()));
                        event.end = Some(EventTime::Date("2026-11-16".into()));
                        event.timezone = if field == "timezone" {
                            Some("UTC".into())
                        } else {
                            None
                        };
                    }
                }
                if update && field.contains("timezone") {
                    runner.reply(write_read(original_row.clone(), confirmed));
                }
                let write = if update {
                    Write::Update {
                        event,
                        revision: "\"revision-1\"".into(),
                    }
                } else {
                    Write::Create(event)
                };
                let error = execute(&backend, &store, write).unwrap_err();
                assert!(
                    matches!(error, CalendarError::Other(ref message) if message.contains(
                        match field {
                            "timezone" => "configured calendar timezone",
                            "missing_timezone" => "requires a calendar timezone",
                            _ => "fractional seconds",
                        }
                    )),
                    "{field}, update={update}: {error:?}"
                );
                assert!(runner
                    .calls
                    .borrow()
                    .iter()
                    .all(|call| call.iter().any(|arg| arg == "read")));
                let changes = store.calendar_changes().unwrap();
                if field == "timezone" {
                    assert_eq!(changes.len(), 1);
                    assert!(changes[0].rejected);
                    assert!(changes[0].undo.is_none());
                } else {
                    assert!(changes.is_empty());
                }
                runner.reply(json!({"id":"object-1.ics"}));
                runner
                    .reply(json!({"contents":"__last_written_source__", "events":[original_row]}));
                let next = execute(&backend, &store, Write::Create(original)).unwrap();
                assert!(matches!(
                    next.mutation,
                    Some(CalendarMutation::Applied { .. })
                ));
                assert_eq!(next.undo.is_some(), !confirmed);
                assert!(runner.replies.borrow().is_empty());
            }
        }
    }
}

#[test]
fn second_preflight_errors_reject_intents_and_release_undo_reservations() {
    use stagecoach_journal::calendar::{execute, Write};
    use stagecoach_types::Store;
    // Undo-create deletes; undo-update overwrites. Both run a second preflight.
    for operation in ["update", "delete", "undo_create", "undo_update"] {
        for failure in ["service", "stale_attendees", "attendees", "not_found"] {
            let (backend, runner) = adapter();
            let store = stagecoach_store::SqliteStore::in_memory().unwrap();
            let event = own(&backend, &runner);
            runner.reply(json!({"id":"object-1.ics"}));
            runner.reply(json!({"contents":"__last_written_source__","events":[own_row()]}));
            let created = execute(&backend, &store, Write::Create(event)).unwrap();
            let event = match created.mutation.as_ref().unwrap() {
                CalendarMutation::Applied {
                    event: Some(event), ..
                } => event.clone(),
                other => panic!("{other:?}"),
            };
            let original_id = if operation == "undo_update" {
                for _ in 0..2 {
                    runner
                        .reply(json!({"contents":"__last_written_source__","events":[own_row()]}));
                }
                runner.reply(json!({"id":"object-1.ics"}));
                runner.reply(json!({"contents":"__last_written_source__","events":[own_row()]}));
                execute(
                    &backend,
                    &store,
                    Write::Update {
                        event: event.clone(),
                        revision: "\"revision-1\"".into(),
                    },
                )
                .unwrap()
                .id
            } else {
                created.id
            };
            let calls_before = runner.calls.borrow().len();
            runner.reply(json!({"contents":"__last_written_source__","events":[own_row()]}));
            match failure {
                "service" => failed(&runner, "temporary network failure"),
                "not_found" => failed(&runner, "WebDAV server returned HTTP 404"),
                _ => {
                    let mut current = row();
                    if failure == "stale_attendees" {
                        current["etag"] = json!("\"revision-2\"");
                    }
                    runner.reply(json!({"contents":"__last_written_source__","events":[current]}));
                }
            }
            let action = match operation {
                "update" => Write::Update {
                    event: event.clone(),
                    revision: "\"revision-1\"".into(),
                },
                "delete" => Write::Delete {
                    calendar: "cal".into(),
                    id: "object-1.ics".into(),
                    revision: "\"revision-1\"".into(),
                },
                _ => Write::Undo(original_id),
            };
            let error = execute(&backend, &store, action).unwrap_err();
            assert!(
                match failure {
                    "service" => matches!(error, CalendarError::Service(_)),
                    "not_found" => matches!(error, CalendarError::NotFound(_)),
                    "stale_attendees" => matches!(error, CalendarError::Conflict(_)),
                    _ => matches!(error, CalendarError::Other(_)),
                },
                "{operation}/{failure}: {error}"
            );
            let calls = runner.calls.borrow();
            assert_eq!(calls.len() - calls_before, 2);
            assert!(calls[calls_before..]
                .iter()
                .all(|a| a.iter().any(|s| s == "read")));
            drop(calls);
            let changes = store.calendar_changes().unwrap();
            let rejected = changes.last().unwrap();
            assert!(rejected.rejected);
            assert!(rejected.mutation.is_none());
            assert!(rejected.undo.is_none());
            assert_eq!(
                store
                    .calendar_change(original_id)
                    .unwrap()
                    .unwrap()
                    .undone_by,
                None
            );

            // A recovered connection must permit an independent write on this calendar.
            let mut independent = event.clone();
            independent.uid = "independent".into();
            let mut independent_row = own_row();
            independent_row["uid"] = json!("independent");
            independent_row["id"] = json!("independent.ics");
            runner.reply(json!({"id":"independent.ics"}));
            runner.reply(json!({"contents":"__last_written_source__","events":[independent_row]}));
            let next = execute(&backend, &store, Write::Create(independent)).unwrap();
            assert!(matches!(
                next.mutation,
                Some(CalendarMutation::Applied { .. })
            ));

            if operation.starts_with("undo_") {
                // Retry the same undo: its first rejected reservation must be released.
                let prior_source = event.source.clone().unwrap();
                for _ in 0..2 {
                    runner.reply(json!({"contents":prior_source,"events":[own_row()]}));
                }
                runner.reply(json!({"id":"object-1.ics"}));
                if operation == "undo_create" {
                    failed(&runner, "WebDAV server returned HTTP 404");
                } else {
                    runner
                        .reply(json!({"contents":"__last_written_source__","events":[own_row()]}));
                }
                let undone = execute(&backend, &store, Write::Undo(original_id)).unwrap();
                assert!(matches!(
                    undone.mutation,
                    Some(CalendarMutation::Applied { .. })
                ));
                assert_eq!(
                    store
                        .calendar_change(original_id)
                        .unwrap()
                        .unwrap()
                        .undone_by,
                    Some(undone.id)
                );
            }
            assert!(runner.replies.borrow().is_empty());
        }
    }
}

#[test]
fn durable_command_and_readback_uncertainty_still_blocks_further_writes() {
    use stagecoach_journal::calendar::{execute, Write};
    use stagecoach_types::Store;
    for operation in ["create", "update", "delete"] {
        for failed_readback in [false, true] {
            let (backend, runner) = adapter();
            let store = stagecoach_store::SqliteStore::in_memory().unwrap();
            let event = own(&backend, &runner);
            if operation != "create" {
                for _ in 0..2 {
                    runner.reply(read(own_row()));
                }
            }
            if failed_readback {
                runner.reply(json!({"id":"object-1.ics"}));
            }
            failed(&runner, "temporary network failure");
            let write = match operation {
                "create" => Write::Create(event.clone()),
                "update" => Write::Update {
                    event: event.clone(),
                    revision: "\"revision-1\"".into(),
                },
                _ => Write::Delete {
                    calendar: "cal".into(),
                    id: event.id.clone(),
                    revision: "\"revision-1\"".into(),
                },
            };
            let change = execute(&backend, &store, write).unwrap();
            assert!(matches!(
                change.mutation,
                Some(CalendarMutation::Unconfirmed { .. })
            ));
            let saved = store.calendar_change(change.id).unwrap().unwrap();
            assert!(!saved.rejected);
            assert!(saved.undo.is_none());
            let calls = runner.calls.borrow().len();
            assert!(execute(&backend, &store, Write::Create(event)).is_err());
            assert_eq!(runner.calls.borrow().len(), calls);
            assert!(runner.replies.borrow().is_empty());
        }
    }
}

#[test]
fn confirmed_attendee_writes_use_conditional_adapter_and_never_offer_undo() {
    use stagecoach_calendula::source;
    use stagecoach_journal::calendar::Write;
    for operation in ["create", "update", "delete"] {
        let (backend, runner) = adapter();
        runner.reply(read(row()));
        let mut event = backend.get("cal", "object-1.ics").unwrap();
        event.source = Some(source::render_with(&event, None, true).unwrap());
        let current = json!({"contents":event.source,"events":[row()]});
        if operation != "create" {
            runner.reply(current.clone());
            runner.reply(current);
        }
        runner.reply(json!({"id":"object-1.ics","queued":false}));
        if operation == "delete" {
            failed(&runner, "WebDAV server returned HTTP 404");
        } else {
            runner.reply(json!({"contents":"__last_written_source__","events":[row()]}));
        }
        let write = match operation {
            "create" => Write::Create(event),
            "update" => Write::Update {
                event,
                revision: "\"revision-1\"".into(),
            },
            _ => Write::Delete {
                calendar: "cal".into(),
                id: "object-1.ics".into(),
                revision: "\"revision-1\"".into(),
            },
        };
        let change = execute_confirmed(
            &backend,
            &stagecoach_store::SqliteStore::in_memory().unwrap(),
            write,
        )
        .unwrap();
        assert!(
            matches!(change.mutation, Some(CalendarMutation::Applied { .. })),
            "{change:?}"
        );
        assert!(change.undo.is_none());
        let calls = runner.calls.borrow();
        let command = calls
            .iter()
            .find(|c| c.iter().any(|a| a == operation))
            .unwrap();
        if operation != "create" {
            assert!(command.contains(&"--if-match=\"revision-1\"".into()));
        }
        if operation != "delete" {
            assert!(command
                .last()
                .unwrap()
                .contains("ATTENDEE;PARTSTAT=ACCEPTED:mailto:guest@example.test"));
        }
        assert!(runner.replies.borrow().is_empty());
    }
}

#[test]
fn confirmed_source_preserves_attendee_parameters_and_rejects_hidden_guests_or_injection() {
    use stagecoach_calendula::source;
    let (backend, runner) = adapter();
    runner.reply(read(row()));
    let mut event = backend.get("cal", "object-1.ics").unwrap();
    let raw = source::render_with(&event, None, true).unwrap().replace(
        "ATTENDEE;PARTSTAT=ACCEPTED:",
        "ATTENDEE;CN=Guest;RSVP=TRUE;PARTSTAT=ACCEPTED:",
    );
    event.title = "Edited".into();
    let rendered = source::render_with(&event, Some(&raw), true).unwrap();
    assert!(rendered.contains("ATTENDEE;CN=Guest;RSVP=TRUE;PARTSTAT=ACCEPTED:"));
    source::validate_with(&rendered, &event, true).unwrap();
    let hidden = rendered.replace(
        "END:VEVENT",
        "ATTENDEE:mailto:hidden@example.test\r\nEND:VEVENT",
    );
    assert!(source::validate_with(&hidden, &event, true).is_err());
    for line in ["RRULE:FREQ=DAILY", "RECURRENCE-ID:20261115T010000Z"] {
        assert!(source::validate_with(
            &rendered.replace("END:VEVENT", &format!("{line}\r\nEND:VEVENT")),
            &event,
            true
        )
        .is_err());
    }
    event.attendees[0].address =
        "mailto:guest@example.test\r\nATTENDEE:mailto:injected@example.test".into();
    assert!(source::render_with(&event, None, true).is_err());
}

#[test]
fn get_object_reads_a_vtodo_through_the_item_api() {
    let (backend, runner) = adapter();
    let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:todo-2\r\nSUMMARY:Renew passport\r\nDUE:20261201T090000Z\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    // `event read` answers an empty events list for a non-VEVENT object.
    runner.reply(json!({"contents": raw, "events": []}));
    runner.reply(json!({"contents": raw, "etag": "\"r9\""}));
    let object = backend.get_object("cal", "todo-2.ics").unwrap();
    assert_eq!(object.revision.as_deref(), Some("\"r9\""));
    assert_eq!(object.events.len(), 1);
    let todo = &object.events[0];
    assert_eq!(todo.component, stagecoach_types::calendar::Component::Todo);
    assert_eq!(todo.uid, "todo-2");
    assert_eq!(
        todo.due,
        Some(EventTime::DateTime("2026-12-01T09:00:00Z".into()))
    );
    assert_eq!(todo.source.as_deref(), Some(raw));
    assert_eq!(
        runner.calls.borrow()[1],
        [
            "--json",
            "--log-level=off",
            "--backend=caldav",
            "--account=personal",
            "item",
            "read",
            "--calendar=cal",
            "--",
            "todo-2.ics"
        ]
    );
    // Reads still work through `get` (its own `event read` + `item read` pair).
    runner.reply(json!({"contents": raw, "events": []}));
    runner.reply(json!({"contents": raw, "etag": "\"r9\""}));
    let one = backend.get("cal", "todo-2.ics").unwrap();
    assert_eq!(one.title, "Renew passport");
}

#[test]
fn one_unreadable_todo_never_fails_the_census() {
    // Production fix: a corrupt item is counted by id, never silently dropped, and the
    // readable ones — including every real due shape — still come back.
    let (backend, runner) = adapter();
    let good_floating = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:good-1\r\nSUMMARY:Floating due\r\nDUE:20261120T090000\r\nSTATUS:NEEDS-ACTION\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    let good_tzid = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:good-2\r\nSUMMARY:TZID due\r\nDUE;TZID=Australia/Sydney:20261120T090000\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    let good_date = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:good-3\r\nSUMMARY:Date due\r\nDUE;VALUE=DATE:20261120\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    let good_dtstart = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:good-4\r\nSUMMARY:Floating DTSTART too\r\nDTSTART:20261120T090000\r\nDUE:20261121T170000\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    let good_completed = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:good-5\r\nSUMMARY:Done\r\nCOMPLETED:20261119T220000Z\r\nSTATUS:COMPLETED\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    let corrupt = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:bad-1\r\nSUMMARY:Broken\r\nDUE:1234567\u{e9}T090000\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    runner.reply(json!({
        "items": [
            {"id": "good-1.ics", "calendarId": "cal", "etag": "\"g1\"", "contents": good_floating.as_bytes()},
            {"id": "bad-1.ics", "calendarId": "cal", "etag": "\"b1\"", "contents": corrupt.as_bytes()},
            {"id": "good-2.ics", "calendarId": "cal", "etag": "\"g2\"", "contents": good_tzid.as_bytes()},
            {"id": "good-3.ics", "calendarId": "cal", "etag": "\"g3\"", "contents": good_date.as_bytes()},
            {"id": "good-4.ics", "calendarId": "cal", "etag": "\"g4\"", "contents": good_dtstart.as_bytes()},
            {"id": "good-5.ics", "calendarId": "cal", "etag": "\"g5\"", "contents": good_completed.as_bytes()},
        ],
        "nextPage": null
    }));
    let census = backend.todos("cal").unwrap();
    assert_eq!(census.todos.len(), 5, "every readable item is returned");
    assert_eq!(
        census.unreadable,
        vec!["bad-1.ics".to_string()],
        "the corrupt one is counted by id"
    );
    // The floating due was read in the adapter's configured zone (Australia/Sydney).
    assert_eq!(
        census.todos.iter().find(|t| t.uid == "good-1").unwrap().due,
        Some(EventTime::DateTime("2026-11-19T22:00:00Z".into()))
    );
    assert_eq!(
        census.todos.iter().find(|t| t.uid == "good-4").unwrap().due,
        Some(EventTime::DateTime("2026-11-21T06:00:00Z".into()))
    );
    assert_eq!(
        census.todos.iter().find(|t| t.uid == "good-3").unwrap().due,
        Some(EventTime::Date("2026-11-20".into()))
    );

    // An unreadable item also survives a later round trip: reading it by id still errors,
    // but the census stays usable.
    runner.reply(json!({"contents": corrupt, "events": []}));
    runner.reply(json!({"contents": corrupt, "etag": "\"b1\""}));
    assert!(backend.get("cal", "bad-1.ics").is_err());
}

#[test]
fn wire_census_defers_intake_for_unknown_objects_but_allows_identified_events() {
    use stagecoach_matters::live::Session;
    use stagecoach_types::{Message, Verdict};
    let event="BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:meeting\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    for (item, allow) in [
        (json!({"id":"absent-contents"}), false),
        (json!({"id":"broken","contents":b"invalid"}), false),
        (json!({"id":"empty","contents":null}), false),
        (
            json!({"id":"missing-event-uid","contents":event.replace("UID:meeting\r\n","").as_bytes()}),
            false,
        ),
        (json!({"id":"meeting","contents":event.as_bytes()}), true),
    ] {
        let (backend, runner) = adapter();
        runner.reply(serde_json::from_str(include_str!("fixtures/caldav-calendars.json")).unwrap());
        for _ in 0..2 {
            runner.reply(json!({"items":[item],"nextPage":null}));
            runner.reply(json!({"items":[],"nextPage":null}));
        }
        let store = stagecoach_store::SqliteStore::in_memory().unwrap();
        let mut session = Session::open(
            &backend,
            &store,
            stagecoach_matters::live::ListScope {
                action: "Tasks",
                waiting: "Both",
                groups: &Default::default(),
            },
            "wire",
            true,
        )
        .unwrap();
        let m:Message=serde_json::from_value(json!({"envelope":{"key":"k","at":{"folder":"Inbox","id":"1"},"from_name":"","from_addr":"a@example.com","subject":"ask","date":"","seen":true,"flagged":false,"has_attachment":false},"attachments":[],"body_text":""})).unwrap();
        let v = Verdict {
            key: m.envelope.key.clone(),
            body: stagecoach_types::VerdictBody::Judged {
                kind: stagecoach_types::Kind::UserAction,
                folder: None,
                content_class: String::new(),
                suggest_delete: false,
                next_step: "Reply".into(),
                deadline: None,
                events: vec![],
                attachment_unread: false,
            },
            model: "fixture".into(),
            policy: String::new(),
            at: 0,
            score: None,
        };
        assert_eq!(
            session
                .intake(&m, &v, "2026-11-25".parse().unwrap(), &[])
                .unwrap()
                == stagecoach_matters::live::IntakeOutcome::Applied,
            allow
        );
    }
}

#[test]
fn mail_event_uid_lookup_reads_whole_objects_and_refuses_incomplete_results() {
    let (backend, runner) = adapter();
    let uid = "stagecoach-mail-event-one,flight@example.test";
    let mut event = own(&backend, &runner);
    event.uid = uid.into();
    let raw = stagecoach_calendula::source::render(&event, None).unwrap();
    assert!(raw.contains("\r\nCLASS:PRIVATE\r\n"));
    runner.reply(
        json!({"items":[{"id":"opaque-resource","contents":raw.as_bytes()}],"nextPage":null}),
    );
    assert!(backend.has_event_uid("cal", uid).unwrap());
    runner.reply(json!({"items":[],"nextPage":"more"}));
    assert!(backend.has_event_uid("cal", uid).is_err());
    runner.reply(json!({"items":[{"id":"broken"}],"nextPage":null}));
    assert!(backend.has_event_uid("cal", uid).is_err());
}

#[test]
fn event_uids_collects_unescaped_vevent_uids_and_fails_closed() {
    let (backend, runner) = adapter();
    let uid_one = "stagecoach-mail-event-one,flight@example.test";
    let uid_two = "stagecoach-mail-event-two;hotel@example.test";
    let mut first = own(&backend, &runner);
    first.uid = uid_one.into();
    let mut second = own(&backend, &runner);
    second.uid = uid_two.into();
    let raw_one = stagecoach_calendula::source::render(&first, None).unwrap();
    let raw_two = stagecoach_calendula::source::render(&second, None).unwrap();
    let raw_todo = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VTODO\r\nUID:todo-ignored@example.test\r\nDTSTAMP:20261115T000000Z\r\nSUMMARY:Ignored todo\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";

    runner.reply(json!({
        "items": [
            {"id": "obj-1", "contents": raw_one.as_bytes()},
            {"id": "obj-2", "contents": raw_two.as_bytes()},
            {"id": "obj-3", "contents": raw_todo.as_bytes()}
        ],
        "nextPage": null
    }));
    let uids = backend.event_uids("cal").unwrap();
    assert_eq!(uids.len(), 2);
    assert!(uids.contains(uid_one));
    assert!(uids.contains(uid_two));
    assert!(!uids.contains("todo-ignored@example.test"));

    runner.reply(json!({"items": [], "nextPage": "more"}));
    assert!(backend.event_uids("cal").is_err());

    runner.reply(json!({"items": [{"id": "broken"}], "nextPage": null}));
    assert!(backend.event_uids("cal").is_err());
}
