mod support;
#[path = "support/todo_lists.rs"]
mod todo_lists;
use serde_json::json;
use stagecoach_journal::testing::FakeMail;
use stagecoach_mcp::{
    core::Core,
    registry::{ActInput, ChangesInput},
    run,
};
use stagecoach_store::SqliteStore;
use stagecoach_types::{calendar::*, Store};
use std::sync::Arc;
use support::*;
#[test]
fn own_events_conditional_writes_snapshot_and_unified_undo() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let c = Arc::new(
        Core::new(
            FakeMail::default(),
            SqliteStore::open(&path).unwrap(),
            vec![],
        )
        .with_calendar(Box::new(calendar()), "UTC".into()),
    );
    let x = ctx();
    let out = c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(
                json!({"event":event()}),
            )
            .unwrap()
            .into(),
            &x,
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .unwrap()
        .into_value()
        .unwrap();
    let e = out["mutation"]["event"].clone();
    assert!(!out.to_string().contains("BEGIN:VCALENDAR"));
    let store = SqliteStore::open(&path).unwrap();
    let saved = store.calendar_changes().unwrap();
    assert_eq!(saved[0].set_id.as_deref(), Some(x.set_id.as_str()));
    assert!(saved[0]
        .proposed
        .as_ref()
        .unwrap()
        .source
        .contains("BEGIN:VCALENDAR"));
    let mut edited = e.clone();
    edited["title"] = json!("Edited");
    let y = ctx();
    assert!(c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::UpdateInput>(
                json!({"event":edited,"expected_revision":"\"wrong\""})
            )
            .unwrap()
            .into(),
            &y
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .is_err());
    let changed = c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::UpdateInput>(
                json!({"event":edited,"expected_revision":e["revision"]}),
            )
            .unwrap()
            .into(),
            &y,
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(changed["mutation"]["event"]["title"], "Edited");
    let undo = c.act(ActInput::Undo { set_id: y.set_id }, &ctx()).unwrap();
    assert_eq!(undo["incomplete"], false);
    assert_eq!(undo["calendar"][0]["undo_available"], false);
    let current = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Get(
            serde_json::from_value(json!({"calendar":"personal","id":e["id"]})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(current["object"]["events"][0]["title"], "Event");
    assert_eq!(
        c.changes(
            ChangesInput {
                pending_id: None,
                set_id: Some(x.set_id)
            },
            &ctx()
        )
        .unwrap()["calendar"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
#[test]
fn attendee_writes_in_run_are_pending_until_apply_then_not_undoable() {
    let c = Arc::new(
        Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(calendar()), "UTC".into()),
    );
    let mut e = event();
    e.attendees.push(Attendee {
        address: "mailto:guest@example.test".into(),
        status: None,
    });
    let x = ctx();
    let r = run::execute(
        c.clone(),
        &format!("return await calendar.create({});", json!({"event":e})),
        &x,
        false,
    );
    assert!(r.error.is_none());
    let p = r.result.unwrap();
    assert_eq!(p["state"], "pending");
    let id = p["pending_id"].as_str().unwrap();
    let token = c.confirmation_preview("owner", id).unwrap().1;
    assert_eq!(
        c.apply(
            json!({"pending_id":id,"card_token":token,"action":"confirm"}),
            &x
        )
        .unwrap()["state"],
        "confirmed"
    );
    let shown = c
        .changes(
            ChangesInput {
                pending_id: None,
                set_id: Some(x.set_id),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(shown["calendar"][0]["undo_available"], false);
    assert!(!shown.to_string().contains("BEGIN:VCALENDAR"));
    // attendee todo writes wait for confirmation like events.
    {
        let c = todo_lists::core_with_lists(FakeMail::default(), SqliteStore::in_memory().unwrap());
        let mut t = todo_lists::todo("invite", Some("2026-11-20"), None);
        t.attendees.push(stagecoach_types::calendar::Attendee {
            address: "mailto:guest@example.test".into(),
            status: None,
        });
        let x = ctx();
        let pending = c
            .calendar_write(
                serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event": t}))
                    .unwrap()
                    .into(),
                &x,
            )
            .map(stagecoach_mcp::registry::CallResult::Calendar)
            .unwrap()
            .into_value()
            .unwrap();
        assert_eq!(pending["state"], "pending");
        let id = pending["pending_id"].as_str().unwrap().to_owned();
        let token = c.confirmation_preview("owner", &id).unwrap().1;
        let applied = c
            .apply(
                json!({"pending_id": id, "card_token": token, "action": "confirm"}),
                &x,
            )
            .unwrap();
        assert_eq!(applied["state"], "confirmed");
        // Attendee writes have no undo, exactly as for events.
        let shown = c
            .changes(
                ChangesInput {
                    pending_id: None,
                    set_id: Some(x.set_id),
                },
                &ctx(),
            )
            .unwrap();
        assert_eq!(shown["calendar"][0]["undo_available"], false);
    }
}
#[test]
fn a_missing_calendar_backend_keeps_the_invitation_available_for_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let core = || {
        Core::new(
            FakeMail::default(),
            SqliteStore::open(&path).unwrap(),
            vec![],
        )
    };
    let ready = core().with_calendar(Box::new(calendar()), "UTC".into());
    let mut invite = event();
    invite.attendees.push(Attendee {
        address: "mailto:guest@example.test".into(),
        status: None,
    });
    let owner = ctx();
    let preview = ready
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event":invite}))
                .unwrap()
                .into(),
            &owner,
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .unwrap()
        .into_value()
        .unwrap();
    let id = preview["pending_id"].as_str().unwrap();
    let token = ready.confirmation_preview(&owner.subject, id).unwrap().1;
    let confirm = json!({"pending_id":id,"card_token":token,"action":"confirm"});
    assert!(core().apply(confirm.clone(), &owner).is_err());
    assert_eq!(
        ready.confirmation_preview(&owner.subject, id).unwrap().1,
        token
    );
    assert_eq!(ready.apply(confirm, &owner).unwrap()["state"], "confirmed");
}

#[test]
fn queued_calendar_write_blocks_further_mutation() {
    let b = calendar();
    *b.next_mutation.borrow_mut() = Some(Ok(CalendarMutation::Queued {
        object_id: "queued".into(),
    }));
    let c = Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )
    .with_calendar(Box::new(b), "UTC".into());
    let x = ctx();
    let v = c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(
                json!({"event":event()}),
            )
            .unwrap()
            .into(),
            &x,
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(v["incomplete"], true);
    assert!(c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(
                json!({"event":event()})
            )
            .unwrap()
            .into(),
            &ctx()
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .is_err());
}

#[test]
fn calendar_crash_keeps_private_snapshot_and_blocks_replay_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let b = calendar();
    b.panic_after_write.set(true);
    let x = ctx();
    let c = Core::new(
        FakeMail::default(),
        SqliteStore::open(&path).unwrap(),
        vec![],
    )
    .with_calendar(Box::new(b), "UTC".into());
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(
                json!({"event":event()})
            )
            .unwrap()
            .into(),
            &x
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)))
    .is_err());
    drop(c);
    let store = SqliteStore::open(&path).unwrap();
    let rows = store.calendar_changes().unwrap();
    assert!(rows[0].mutation.is_none());
    assert!(rows[0].proposed.is_some());
    assert_eq!(rows[0].set_id.as_deref(), Some(x.set_id.as_str()));
    let c = Core::new(FakeMail::default(), store, vec![])
        .with_calendar(Box::new(calendar()), "UTC".into());
    assert!(c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(
                json!({"event":event()})
            )
            .unwrap()
            .into(),
            &ctx()
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .is_err());
}
#[test]
fn confirmation_rechecks_etag_and_current_attendees_before_update_or_delete() {
    let c = Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )
    .with_calendar(Box::new(calendar()), "UTC".into());
    let created = c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(
                json!({"event":event()}),
            )
            .unwrap()
            .into(),
            &ctx(),
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .unwrap()
        .into_value()
        .unwrap();
    let original = created["mutation"]["event"].clone();
    let mut invitation = original.clone();
    invitation["attendees"] = json!([{"address":"mailto:guest@example.test","status":null}]);
    let x = ctx();
    let pending = c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::UpdateInput>(
                json!({"event":invitation,"expected_revision":original["revision"]}),
            )
            .unwrap()
            .into(),
            &x,
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(pending["state"], "pending");
    let id = pending["pending_id"].as_str().unwrap();
    let token = c.confirmation_preview("owner", id).unwrap().1;
    let mut later = original.clone();
    later["title"] = json!("Later edit");
    c.calendar_write(
        serde_json::from_value::<stagecoach_mcp::calendar::UpdateInput>(
            json!({"event":later,"expected_revision":original["revision"]}),
        )
        .unwrap()
        .into(),
        &ctx(),
    )
    .map(stagecoach_mcp::registry::CallResult::Calendar)
    .unwrap()
    .into_value()
    .unwrap();
    assert_eq!(
        c.apply(
            json!({"pending_id":id,"card_token":token,"action":"confirm"}),
            &x
        )
        .unwrap()["state"],
        "rejected"
    );
    let mut guest = event();
    guest.uid = "guest-event".into();
    guest.attendees.push(Attendee {
        address: "mailto:g@example.test".into(),
        status: None,
    });
    let x = ctx();
    let p = c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event":guest}))
                .unwrap()
                .into(),
            &x,
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .unwrap()
        .into_value()
        .unwrap();
    let id = p["pending_id"].as_str().unwrap();
    let token = c.confirmation_preview("owner", id).unwrap().1;
    let result = c
        .apply(
            json!({"pending_id":id,"card_token":token,"action":"confirm"}),
            &x,
        )
        .unwrap();
    let event = &result["result"]["mutation"]["event"];
    let p = c
        .calendar_write(serde_json::from_value::<stagecoach_mcp::calendar::DeleteInput>(json!({"calendar":"personal","id":event["id"],"expected_revision":event["revision"]})).unwrap().into(), &ctx()).map(stagecoach_mcp::registry::CallResult::Calendar)
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(p["state"], "pending");
    assert_eq!(p["before"]["attendees"].as_array().unwrap().len(), 1);
}
#[test]
fn dependent_calendar_updates_and_create_undo_as_one_set() {
    for created_in_set in [false, true] {
        let c = Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(calendar()), "UTC".into());
        let x = ctx();
        let initial = if created_in_set { x.clone() } else { ctx() };
        let mut e = c
            .calendar_write(
                serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(
                    json!({"event":event()}),
                )
                .unwrap()
                .into(),
                &initial,
            )
            .map(stagecoach_mcp::registry::CallResult::Calendar)
            .unwrap()
            .into_value()
            .unwrap()["mutation"]["event"]
            .clone();
        let id = e["id"].clone();
        for title in ["First edit", "Second edit"] {
            e["title"] = json!(title);
            e = c
                .calendar_write(
                    serde_json::from_value::<stagecoach_mcp::calendar::UpdateInput>(
                        json!({"event":e,"expected_revision":e["revision"]}),
                    )
                    .unwrap()
                    .into(),
                    &x,
                )
                .map(stagecoach_mcp::registry::CallResult::Calendar)
                .unwrap()
                .into_value()
                .unwrap()["mutation"]["event"]
                .clone();
        }
        let r = c.act(ActInput::Undo { set_id: x.set_id }, &ctx()).unwrap();
        assert_eq!(r["incomplete"], false, "{r}");
        let result = c.calendar_read(stagecoach_mcp::calendar::ReadRequest::Get(
            serde_json::from_value(json!({"calendar":"personal","id":id})).unwrap(),
        ));
        if created_in_set {
            assert!(result.is_err());
        } else {
            assert_eq!(
                result.unwrap().into_value().unwrap()["object"]["events"][0]["title"],
                "Event"
            );
        }
    }
}

#[test]
fn event_constructed_using_help_contract_keeps_title_and_description() {
    let c = Arc::new(
        Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(calendar()), "UTC".into()),
    );
    let mut e = event();
    e.title = "Published title".into();
    e.description = Some("Published description".into());
    let script=format!("const h=await help('calendar.create'); if(!h.input.$defs.Event.properties.title || !h.input.$defs.Event.properties.description) throw Error('missing fields'); return await calendar.create({});",json!({"event":e}));
    let r = run::execute(c, &script, &ctx(), false);
    assert!(r.error.is_none());
    let result = r.result.unwrap();
    assert_eq!(result["mutation"]["event"]["title"], "Published title");
    assert_eq!(
        result["mutation"]["event"]["description"],
        "Published description"
    );
    // schema annotations do not erase event properties.
    {
        let functions = stagecoach_mcp::registry::functions();
        let create = functions
            .iter()
            .find(|f| f.name == "calendar.create")
            .unwrap();
        let event = &create.input_schema["$defs"]["Event"];
        assert_eq!(event["properties"]["title"]["type"], "string");
        assert!(event["properties"].get("description").is_some());
        let catalog = stagecoach_mcp::run::description(&functions);
        let event_line = catalog
            .lines()
            .find(|s| s.starts_with("type Event="))
            .unwrap();
        assert!(event_line.contains("title:string"));
        assert!(event_line.contains("description"));
    }
}
#[test]
fn dependent_undo_resumes_from_persisted_reversal_after_reopen() {
    use stagecoach_journal::calendar::{execute_in_set, Write};
    for unrelated in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let store = SqliteStore::open(&path).unwrap();
        let b = calendar();
        let created =
            execute_in_set(&b, &store, Write::Create(event()), Some("original-set")).unwrap();
        let mut e = match created.mutation.unwrap() {
            CalendarMutation::Applied { event: Some(e), .. } => e,
            _ => panic!(),
        };
        let revision = e.revision.clone().unwrap();
        e.title = "Updated".into();
        let update = execute_in_set(
            &b,
            &store,
            Write::Update { event: e, revision },
            Some("original-set"),
        )
        .unwrap();
        let reversed = execute_in_set(
            &b,
            &store,
            Write::Undo(update.id),
            Some("first-undo-attempt"),
        )
        .unwrap();
        if unrelated {
            let mut e = match reversed.mutation.unwrap() {
                CalendarMutation::Applied { event: Some(e), .. } => e,
                _ => panic!(),
            };
            let revision = e.revision.clone().unwrap();
            e.title = "Unrelated".into();
            execute_in_set(
                &b,
                &store,
                Write::Update { event: e, revision },
                Some("different-set"),
            )
            .unwrap();
        }
        drop(store);
        let c = Core::new(
            FakeMail::default(),
            SqliteStore::open(&path).unwrap(),
            vec![],
        )
        .with_calendar(Box::new(b), "UTC".into());
        let r = c
            .act(
                ActInput::Undo {
                    set_id: "original-set".into(),
                },
                &ctx(),
            )
            .unwrap();
        assert_eq!(r["incomplete"], unrelated);
        let events=c.calendar_read(stagecoach_mcp::calendar::ReadRequest::Events(serde_json::from_value(json!({"calendar":"personal","from":"2026-11-15T00:00:00Z","to":"2026-11-16T00:00:00Z"})).unwrap())).unwrap().into_value().unwrap();
        assert_eq!(
            events["events"].as_array().unwrap().len(),
            usize::from(unrelated)
        );
        if unrelated {
            assert_eq!(events["events"][0]["title"], "Unrelated");
        }
    }
    // dependent undo does not adopt unrelated edit revision.
    {
        let c = Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(calendar()), "UTC".into());
        let x = ctx();
        let mut e = c
            .calendar_write(
                serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(
                    json!({"event":event()}),
                )
                .unwrap()
                .into(),
                &x,
            )
            .map(stagecoach_mcp::registry::CallResult::Calendar)
            .unwrap()
            .into_value()
            .unwrap()["mutation"]["event"]
            .clone();
        e["title"] = json!("Set edit");
        e = c
            .calendar_write(
                serde_json::from_value::<stagecoach_mcp::calendar::UpdateInput>(
                    json!({"event":e,"expected_revision":e["revision"]}),
                )
                .unwrap()
                .into(),
                &x,
            )
            .map(stagecoach_mcp::registry::CallResult::Calendar)
            .unwrap()
            .into_value()
            .unwrap()["mutation"]["event"]
            .clone();
        e["title"] = json!("Unrelated edit");
        let id = e["id"].clone();
        c.calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::UpdateInput>(
                json!({"event":e,"expected_revision":e["revision"]}),
            )
            .unwrap()
            .into(),
            &ctx(),
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .unwrap()
        .into_value()
        .unwrap();
        assert_eq!(
            c.act(ActInput::Undo { set_id: x.set_id }, &ctx()).unwrap()["incomplete"],
            true
        );
        assert_eq!(
            c.calendar_read(stagecoach_mcp::calendar::ReadRequest::Get(
                serde_json::from_value(json!({"calendar":"personal","id":id})).unwrap()
            ))
            .unwrap()
            .into_value()
            .unwrap()["object"]["events"][0]["title"],
            "Unrelated edit"
        );
    }
}

#[test]
fn oversized_calendar_results_and_sets_remain_reviewable_and_undoable() {
    for (count, length) in [(1, 60_000), (2, 30_000), (20, 3_000)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let c = Arc::new(
            Core::new(
                FakeMail::default(),
                SqliteStore::open(&path).unwrap(),
                vec![],
            )
            .with_calendar(Box::new(calendar()), "UTC".into()),
        );
        let x = ctx();
        let source = format!(
            "for (let n=0; n<{count}; n++) {{ const e={}; e.uid='large-'+n; e.title='界'.repeat({length}<60000?3000:1); e.description='x'.repeat({length}); const r=await calendar.create({{event:e}}); if(r.mutation.state!=='applied'||!r.undo_available) throw Error('missing outcome'); }} return 'created';",
            serde_json::to_string(&event()).unwrap());
        let result = run::execute(c.clone(), &source, &x, false);
        assert!(
            result.error.is_none(),
            "{:?}",
            result.error.as_ref().map(|e| &e.message)
        );
        assert!(!result.incomplete);
        let store = SqliteStore::open(&path).unwrap();
        let stored = store.calendar_changes().unwrap();
        assert_eq!(stored.len(), count);
        for row in &stored {
            assert_eq!(
                row.proposed
                    .as_ref()
                    .unwrap()
                    .event
                    .description
                    .as_ref()
                    .unwrap()
                    .len(),
                length
            );
            assert!(row
                .proposed
                .as_ref()
                .unwrap()
                .source
                .replace("\r\n ", "")
                .replace("\r\n\t", "")
                .contains(&"x".repeat(length)));
            assert!(row.undo.is_some());
            assert!(matches!(
                row.mutation,
                Some(CalendarMutation::Applied { .. })
            ));
        }
        let shown = c
            .changes(
                ChangesInput {
                    set_id: Some(x.set_id.clone()),
                    pending_id: None,
                },
                &ctx(),
            )
            .unwrap();
        let shown = serde_json::to_value(
            support::render("changes", &json!({"set_id":x.set_id}), shown).unwrap(),
        )
        .unwrap();
        assert!(shown.to_string().len() < 24_000);
        // Calendar history is a typed page: shown rows plus a continuation for the rest.
        let mut seen = shown["calendar"]["items"].as_array().unwrap().len();
        assert_eq!(shown["calendar"]["total"], count);
        assert_eq!(shown["calendar"]["items"][0]["state"], "executed");
        let mut next = shown.get("next").cloned();
        let mut pages = 0;
        while let Some(call) = next {
            let Some(stagecoach_mcp::output::Resolution::Output(page)) =
                stagecoach_mcp::output::resolve("changes", &call["args"], "").unwrap()
            else {
                panic!("expected a response snapshot");
            };
            assert!(stagecoach_mcp::output::Outcome::wire_bytes(&page, "changes") <= 24_000);
            let page = serde_json::to_value(page).unwrap();
            if let Some(rows) = page["value"]
                .as_object()
                .and_then(|v| v.get("calendar"))
                .and_then(|c| c["items"].as_array())
                .or_else(|| page["calendar"]["items"].as_array())
            {
                seen += rows.len();
            }
            next = page.get("next").cloned();
            pages += 1;
            assert!(pages < 200);
        }
        assert_eq!(seen, count, "every calendar record stays reachable");
        assert_eq!(shown["incomplete"], false);
        let undo = c
            .act(
                ActInput::Undo {
                    set_id: x.set_id.clone(),
                },
                &ctx(),
            )
            .unwrap();
        assert_eq!(undo["incomplete"], false);
        let undo = serde_json::to_value(support::render("act", &json!({}), undo).unwrap()).unwrap();
        assert!(undo.to_string().len() < 24_000);
        let remaining = c.calendar_read(stagecoach_mcp::calendar::ReadRequest::Events(serde_json::from_value(json!({"calendar":"personal","from":"2026-11-15T00:00:00Z","to":"2026-11-16T00:00:00Z"})).unwrap())).unwrap().into_value().unwrap();
        assert_eq!(remaining["events"], json!([]));
        let reviewed = c
            .changes(
                ChangesInput {
                    set_id: Some(x.set_id),
                    pending_id: None,
                },
                &ctx(),
            )
            .unwrap();
        assert!(reviewed["calendar"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["undone_by"].is_number()));
    }
    // calendar identity is not limited by the presentation budget.
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let c = Core::new(
            FakeMail::default(),
            SqliteStore::open(&path).unwrap(),
            vec![],
        )
        .with_calendar(Box::new(calendar()), "UTC".into());
        let mut e = event();
        e.uid = "x".repeat(300);
        let result = c
            .calendar_write(
                serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event":e}))
                    .unwrap()
                    .into(),
                &ctx(),
            )
            .map(stagecoach_mcp::registry::CallResult::Calendar)
            .unwrap()
            .into_value()
            .unwrap();
        assert_eq!(result["mutation"]["event"]["uid"], "x".repeat(300));
        assert_eq!(
            SqliteStore::open(&path)
                .unwrap()
                .calendar_changes()
                .unwrap()
                .len(),
            1
        );
        let events = c.calendar_read(stagecoach_mcp::calendar::ReadRequest::Events(serde_json::from_value(json!({"calendar":"personal","from":"2026-11-15T00:00:00Z","to":"2026-11-16T00:00:00Z"})).unwrap())).unwrap().into_value().unwrap();
        assert_eq!(events["events"][0]["uid"], "x".repeat(300));
    }
}

#[test]
fn aggregate_calendar_history_compacts_event_details_without_losing_records() {
    let c = Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )
    .with_calendar(Box::new(calendar()), "UTC".into());
    let x = ctx();
    for n in 0..60 {
        let mut e = event();
        e.uid = format!("history-{n}");
        e.description = Some("x".repeat(200));
        let result = c
            .calendar_write(
                serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event":e}))
                    .unwrap()
                    .into(),
                &x,
            )
            .map(stagecoach_mcp::registry::CallResult::Calendar)
            .unwrap()
            .into_value()
            .unwrap();
        assert!(result["mutation"]["event"].is_object());
    }
    let shown = c
        .changes(
            ChangesInput {
                set_id: Some(x.set_id),
                pending_id: None,
            },
            &ctx(),
        )
        .unwrap();
    let shown =
        serde_json::to_value(support::render("changes", &json!({}), shown).unwrap()).unwrap();
    assert!(shown.to_string().len() < 24_000);
    let records = shown["calendar"]["items"].as_array().unwrap();
    assert!(!records.is_empty());
    assert!(records.len() <= 60);
    if records.len() < 60 {
        assert_eq!(shown["calendar"]["total"], 60);
        assert!(
            shown["next"].is_object(),
            "a page must continue, not drop records"
        );
    }
    for row in records {
        assert_eq!(row["state"], "executed");
        assert!(row["object_id"].is_string() || row["subject"].is_string());
        assert_eq!(row["undo_available"], true);
    }
}

#[test]
fn registry_rejects_malformed_calendar_requests_before_backend_dispatch() {
    use stagecoach_mcp::registry::{functions, FunctionError};
    let core = Arc::new(Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    for f in functions()
        .into_iter()
        .filter(|f| f.name == "agenda" || f.name.starts_with("calendar."))
    {
        // All requests reject unknown fields, even when a backend is unavailable.
        assert!(
            matches!(
                (f.handler)(&core, json!({"unexpected":true}), &ctx()),
                Err(FunctionError::InvalidArguments)
            ),
            "{}",
            f.name
        );
    }
}
