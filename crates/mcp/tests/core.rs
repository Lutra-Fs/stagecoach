mod support;
use serde_json::json;
use stagecoach_journal::testing::{FakeMail, MoveFault};
use stagecoach_mcp::{
    core::{Core, Ctx},
    registry::{ActInput, ChangesInput, StatusInput},
    run,
};
use stagecoach_store::SqliteStore;
use stagecoach_types::*;
use std::sync::Arc;
use support::*;
fn status_page(c: &Core) -> serde_json::Value {
    serde_json::to_value(
        support::render(
            "status",
            &json!({}),
            c.status(StatusInput::default(), &ctx()).unwrap(),
        )
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn two_thousand_messages_are_bounded_and_page_without_changing_identity() {
    let mail = FakeMail::new((0..2000).map(|i| {
        let mut m = message(i);
        m.envelope.subject = "x".repeat(10000);
        m
    }));
    let store = SqliteStore::in_memory().unwrap();
    for i in 0..2000 {
        let body = match i % 4 {
            0 => VerdictBody::Judged {
                kind: Kind::UserAction,
                folder: None,
                content_class: "action".into(),
                suggest_delete: false,
                next_step: "Next".into(),
                deadline: None,
                events: vec![],
                attachment_unread: false,
            },
            1 => VerdictBody::Judged {
                kind: Kind::Waiting,
                folder: None,
                content_class: "waiting".into(),
                suggest_delete: false,
                next_step: "Wait".into(),
                deadline: None,
                events: vec![],
                attachment_unread: false,
            },
            2 => VerdictBody::Unjudgeable {
                error: "Invalid response".into(),
                fail_count: 1,
                retry_after: 1,
            },
            _ => continue,
        };
        store
            .put_verdict(&Verdict {
                key: message(i).envelope.key,
                body,
                model: "fixture".into(),
                policy: "fixture".into(),
                at: 0,
                score: None,
            })
            .unwrap();
    }
    let c = Core::new(mail, store, vec![]);
    let v = status_page(&c);
    assert_eq!(v["total"], 2000);
    for group in ["todos", "waiting", "unjudgeable", "pending_classification"] {
        assert_eq!(v["counts"][group], 500);
        let page = &v["groups"][group];
        assert!(page["items"].as_array().unwrap().len() <= 500);
        assert!(
            !page["items"].as_array().unwrap().is_empty(),
            "no progress in {group}"
        );
    }
    // The first page stays inside the status wire budget (36,000), rows clipped to fit.
    assert!(v.to_string().len() < 36_000);
    for group in ["todos", "waiting", "unjudgeable", "pending_classification"] {
        let p = &v["groups"][group];
        let mut keys: std::collections::BTreeSet<String> = p["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["key"].as_str().unwrap().into())
            .collect();
        let mut next = p.get("next").cloned();
        let mut steps = 0;
        while let Some(n) = next {
            // The deferred chain may end on a stateless recovery call (read/query) for the
            // last row's own clipped field; only `_page` handles continue this chain.
            if n["args"].get("_page").is_none() {
                assert_eq!(n["tool"], "read", "status rows recover through read");
                break;
            }
            let Some(stagecoach_mcp::output::Resolution::Output(out)) =
                stagecoach_mcp::output::resolve("status", &n["args"], "").unwrap()
            else {
                panic!("missing continuation");
            };
            // A continuation page is bounded by the item budget whichever tool it continues.
            assert!(out.wire_bytes("status") <= 24_000);
            let page = serde_json::to_value(out).unwrap();
            // Deferred rows arrive packed to that budget, several to a page.
            let rows = rows_of(&page);
            assert!(
                !rows.is_empty(),
                "a continuation page always advances: {page}"
            );
            assert_eq!(page["shown"].as_u64(), Some(rows.len() as u64));
            for row in &rows {
                assert!(
                    keys.insert(row["key"].as_str().unwrap().into()),
                    "repeated row in {group}"
                );
            }
            next = page.get("next").cloned();
            steps += 1;
            assert!(steps <= 500, "group {group} never terminated");
        }
        assert_eq!(keys.len(), 500, "lost rows in {group}");
    }
    // escaping heavy presentation text shortens the page instead of failing.
    {
        let q = "\"".repeat(160);
        let mail = FakeMail::new((0..2000).map(|i| {
            let mut m = message(i);
            m.envelope.subject = q.clone();
            m.envelope.from_name = q.clone();
            m
        }));
        let store = SqliteStore::in_memory().unwrap();
        for i in 0..2000 {
            let body = match i % 4 {
                0 => VerdictBody::Judged {
                    kind: Kind::UserAction,
                    folder: None,
                    content_class: "action".into(),
                    suggest_delete: false,
                    next_step: q.clone(),
                    deadline: None,
                    events: vec![],
                    attachment_unread: false,
                },
                1 => VerdictBody::Judged {
                    kind: Kind::Waiting,
                    folder: None,
                    content_class: "waiting".into(),
                    suggest_delete: false,
                    next_step: q.clone(),
                    deadline: None,
                    events: vec![],
                    attachment_unread: false,
                },
                2 => VerdictBody::Unjudgeable {
                    error: q.clone(),
                    fail_count: 1,
                    retry_after: 1,
                },
                _ => continue,
            };
            store
                .put_verdict(&Verdict {
                    key: message(i).envelope.key,
                    body,
                    model: "fixture".into(),
                    policy: "fixture".into(),
                    at: 0,
                    score: None,
                })
                .unwrap();
        }
        let c = Core::new(mail, store, vec![]);
        let v = status_page(&c);
        assert!(v.to_string().len() < 36_000);
        let mut shown = 0;
        for group in ["todos", "waiting", "unjudgeable", "pending_classification"] {
            assert_eq!(v["counts"][group], 500);
            let n = v["groups"][group]["items"].as_array().unwrap().len();
            shown += n;
            // A truncated group always names its continuation: a cursor or a deferred-row chain.
            assert!(
                v["groups"][group]["next"].is_object() || v["groups"][group]["truncated"] != true,
                "group {group} truncated without a continuation"
            );
        }
        assert!(shown > 0, "at least some rows still fit");
        // The advertised immutable handle continues the original census.
        let next = &v["groups"]["todos"]["next"];
        assert!(matches!(
            stagecoach_mcp::output::resolve("status", &next["args"], "").unwrap(),
            Some(stagecoach_mcp::output::Resolution::Output(_))
        ));
    }
}

#[test]
fn query_omits_all_writes_and_oversized_results_are_clipped() {
    let c = Arc::new(Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let v = run::execute(
        c.clone(),
        "return [typeof mail.act,typeof mail.send,typeof calendar.create,typeof apply,typeof run];",
        &ctx(),
        true,
    );
    assert_eq!(
        v.result.unwrap(),
        json!([
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            "undefined"
        ])
    );
    let v = run::execute(c.clone(), "return 'x'.repeat(60000);", &ctx(), true);
    assert!(v.error.is_none());
    let v = call(
        &c,
        "query",
        json!({"source":"return 'x'.repeat(60000);"}),
        &ctx(),
    )
    .unwrap();
    assert_eq!(v["truncated"], true);
    assert!(v.to_string().len() < 50000);
    let v = run::execute(c.clone(), "return await help('mail.search');", &ctx(), true);
    assert!(v.result.unwrap()["input"].is_object());
    let r = run::execute(c.clone(), "return 'x'.repeat(60000);", &ctx(), false);
    assert!(r.error.is_none());
}
#[test]
fn one_run_groups_draft_and_dependent_move_and_undo_restores_before_deletion() {
    let mail = Arc::new(FakeMail::default());
    let c = Arc::new(Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec!["Drafts".into()],
    ));
    let x = ctx();
    let source="await mail.draft({to:'a@example.test',subject:'Draft',body:'body'}); await mail.act({action:'move',keys:['draft-1@fixture'],folder:'Drafts',to:'Archive'}); return 7;";
    let r = run::execute(c.clone(), source, &x, false);
    assert!(r.error.is_none(), "{:?}", serde_json::to_value(&r));
    assert_eq!(r.result.unwrap(), 7);
    let sets = c.changes(ChangesInput::default(), &x).unwrap();
    assert_eq!(sets["sets"][0]["set_id"], json!(x.set_id));
    // The recent list says what the set is in words, with the time of its last item.
    assert_eq!(sets["sets"][0]["label"], json!("Draft archived"));
    assert!(sets["sets"][0]["at"].as_i64().is_some());
    let changes = c
        .changes(
            ChangesInput {
                pending_id: None,
                set_id: Some(x.set_id.clone()),
            },
            &x,
        )
        .unwrap();
    assert_eq!(changes["items"].as_array().unwrap().len(), 1);
    assert_eq!(changes["changes"].as_array().unwrap().len(), 1);
    assert!(c
        .act(
            ActInput::Undo {
                set_id: x.set_id.clone()
            },
            &Ctx::new("other")
        )
        .is_err());
    assert!(mail
        .find("Archive", &MailKey("draft-1@fixture".into()))
        .unwrap()
        .is_some());
    assert!(mail.deleted().is_empty());
    let undo = c.act(ActInput::Undo { set_id: x.set_id }, &ctx()).unwrap();
    assert_eq!(undo["incomplete"], false);
    assert!(mail
        .find("Trash", &MailKey("draft-1@fixture".into()))
        .unwrap()
        .is_some());
    assert!(mail
        .find("Archive", &MailKey("draft-1@fixture".into()))
        .unwrap()
        .is_none());
    // reverse dependent moves newest first.
    {
        let mail = Arc::new(FakeMail::new([message(1)]));
        let c = Arc::new(Core::new(
            Mail(mail.clone()),
            SqliteStore::in_memory().unwrap(),
            vec!["Work".into()],
        ));
        let x = ctx();
        let r=run::execute(c.clone(),"await mail.act({action:'archive',keys:['1@fixture'],folder:'Inbox'}); return await mail.act({action:'move',keys:['1@fixture'],folder:'Archive',to:'Work'});",&x,false);
        assert!(r.error.is_none());
        let r = c.act(ActInput::Undo { set_id: x.set_id }, &ctx()).unwrap();
        assert_eq!(r["incomplete"], false);
        assert!(mail
            .find("Inbox", &MailKey("1@fixture".into()))
            .unwrap()
            .is_some());
    }
    // unresolved move still blocks draft deletion.
    {
        let mail = Arc::new(FakeMail::default());
        let c = Core::new(
            Mail(mail.clone()),
            SqliteStore::in_memory().unwrap(),
            vec!["Drafts".into()],
        );
        let x = ctx();
        c.draft(draft(), &x).unwrap();
        c.act(
            ActInput::Archive {
                keys: vec!["draft-1@fixture".into()],
                folder: "Drafts".into(),
            },
            &x,
        )
        .unwrap();
        mail.script(MoveFault::Noop);
        let result = c.act(ActInput::Undo { set_id: x.set_id }, &ctx()).unwrap();
        assert_eq!(result["incomplete"], true);
        assert_eq!(mail.list("Archive", 100).unwrap().len(), 1);
        assert!(mail.list("Trash", 100).unwrap().is_empty());
    }
}
#[test]
fn interruption_leaves_completed_writes_inspectable_and_unbounded_runs_succeed() {
    let mail = Arc::new(FakeMail::default());
    let c = Arc::new(Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    let r = run::execute(
        c.clone(),
        "for(let i=0;i<5;i++) await mail.draft({to:'a@example.test',subject:'draft',body:'body'}); throw new Error('stop');",
        &x,
        false,
    );
    assert!(r.error.is_some());
    assert_eq!(mail.saved().len(), 5);
    assert_eq!(
        c.changes(
            ChangesInput {
                pending_id: None,
                set_id: Some(x.set_id)
            },
            &ctx()
        )
        .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    // More than 20 reversible drafts in one run succeed without an artificial cap.
    let y = ctx();
    let r = run::execute(
        c.clone(),
        "for(let i=0;i<21;i++) await mail.draft({to:'a@example.test',subject:'draft',body:'body'}); return null;",
        &y,
        false,
    );
    assert!(r.error.is_none(), "{:?}", r.error);
    assert_eq!(
        c.changes(
            ChangesInput {
                pending_id: None,
                set_id: Some(y.set_id)
            },
            &ctx()
        )
        .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        21
    );
}

#[test]
fn crashes_at_move_boundaries_keep_intents_and_set_membership() {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    for stage in 0..3 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let mail = Arc::new(FakeMail::new([message(1)]));
        match stage {
            0 => mail.script(MoveFault::CrashBefore),
            1 => mail.script(MoveFault::CrashAfter),
            _ => mail.crash_before_finish(),
        };
        let x = ctx();
        let c = Core::new(
            Mail(mail.clone()),
            SqliteStore::open(&path).unwrap(),
            vec![],
        );
        assert!(catch_unwind(AssertUnwindSafe(|| c.act(
            ActInput::Archive {
                keys: vec!["1@fixture".into()],
                folder: "Inbox".into()
            },
            &x
        )))
        .is_err());
        drop(c);
        let store = SqliteStore::open(&path).unwrap();
        let intents = store.open_intents().unwrap();
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].set_id.as_deref(), Some(x.set_id.as_str()));
        let c = Core::new(Mail(mail.clone()), store, vec![]);
        let r = c.act(ActInput::Undo { set_id: x.set_id }, &ctx()).unwrap();
        assert_eq!(r["incomplete"], false);
        assert!(mail
            .find("Inbox", &MailKey("1@fixture".into()))
            .unwrap()
            .is_some());
    }
    // moves have atomic membership and survive uncertain return and restart.
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let mail = Arc::new(FakeMail::new([message(1)]));
        mail.script(MoveFault::ServiceAfter);
        let x = ctx();
        {
            let c = Core::new(
                Mail(mail.clone()),
                SqliteStore::open(&path).unwrap(),
                vec![],
            );
            let v = c
                .act(
                    ActInput::Archive {
                        keys: vec!["1@fixture".into()],
                        folder: "Inbox".into(),
                    },
                    &x,
                )
                .unwrap();
            assert_eq!(v["incomplete"], true);
        }
        let store = SqliteStore::open(&path).unwrap();
        let intent = store.open_intents().unwrap().remove(0);
        assert_eq!(intent.set_id.as_deref(), Some(x.set_id.as_str()));
        assert!(intent.label.unwrap().contains("Subject"));
        let c = Core::new(Mail(mail.clone()), store, vec![]);
        let v = c
            .act(
                ActInput::Undo {
                    set_id: x.set_id.clone(),
                },
                &ctx(),
            )
            .unwrap();
        assert_eq!(v["incomplete"], false);
        assert!(mail
            .find("Inbox", &MailKey("1@fixture".into()))
            .unwrap()
            .is_some());
    }
}

#[test]
fn one_store_schema_has_no_presentation_or_workflow_tables() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let c = Arc::new(Core::new(
        FakeMail::new([message(1)]),
        SqliteStore::open(&path).unwrap(),
        vec![],
    ));
    let x = ctx();
    let r=run::execute(c,"await mail.draft({to:'a@example.test',subject:'draft',body:'body'}); return await mail.act({action:'archive',keys:['1@fixture'],folder:'Inbox'});",&x,false);
    assert!(r.error.is_none());
    let db = rusqlite::Connection::open(&path).unwrap();
    for (table, state) in [
        (
            "moves",
            serde_json::to_string(&MoveState::Executed).unwrap(),
        ),
        ("outbox", "saved".into()),
    ] {
        let count: i64 = db
            .query_row(
                &format!("SELECT count(*) FROM {table} WHERE set_id=? AND state=?"),
                (&x.set_id, state),
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "{table}");
    }
    let tables:Vec<String>=db.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap().query_map([],|r|r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(
        tables,
        [
            "calendar_changes",
            "change_seq",
            "closed_sets",
            "deferred_matter_mails",
            "hands_off",
            "matter_deliveries",
            "matter_imports",
            "matter_keys",
            "matter_mails",
            "matter_sent_receipts",
            "matters",
            "move_verdicts",
            "moves",
            "outbox",
            "sent_headers",
            "settings",
            "verdicts"
        ]
    );
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM settings WHERE key LIKE 'mcp.%'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}
#[test]
fn failed_intent_insert_prevents_remote_move() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = SqliteStore::open(&path).unwrap();
    rusqlite::Connection::open(&path).unwrap().execute_batch("CREATE TRIGGER fail_intent BEFORE INSERT ON moves BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    let mail = Arc::new(FakeMail::new([message(1)]));
    let c = Core::new(Mail(mail.clone()), store, vec![]);
    let r = c
        .act(
            ActInput::Archive {
                keys: vec!["1@fixture".into()],
                folder: "Inbox".into(),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(r["incomplete"], true);
    assert!(mail
        .find("Inbox", &MailKey("1@fixture".into()))
        .unwrap()
        .is_some());
    assert!(mail
        .find("Archive", &MailKey("1@fixture".into()))
        .unwrap()
        .is_none());
}
#[test]
fn core_rejects_identity_change_between_resolution_and_read() {
    struct Racy;
    impl MailBackend for Racy {
        fn read(&self, _: &Location) -> Result<Message, BackendError> {
            Ok(message(2))
        }
        fn find(&self, _: &str, _: &MailKey) -> Result<Option<Location>, BackendError> {
            Ok(Some(message(1).envelope.at))
        }
        fn list(&self, _: &str, _: usize) -> Result<Vec<Envelope>, BackendError> {
            unreachable!()
        }
        fn folders(&self) -> Result<Vec<String>, BackendError> {
            unreachable!()
        }
        fn search(&self, _: &str, _: &str, _: usize) -> Result<Vec<Envelope>, BackendError> {
            unreachable!()
        }
        fn move_mail(&self, _: &Location, _: &str) -> Result<(), BackendError> {
            unreachable!()
        }
        fn send(&self, _: &MailComposition) -> Result<(), BackendError> {
            unreachable!()
        }
        fn save_draft(&self, _: &MailComposition) -> Result<SavedDraft, BackendError> {
            unreachable!()
        }
        fn delete_draft(&self, _: &SavedDraft) -> Result<(), BackendError> {
            unreachable!()
        }
    }
    let c = Arc::new(Core::new(Racy, SqliteStore::in_memory().unwrap(), vec![]));
    assert!(call(
        &c,
        "read",
        json!({"key":"1@fixture","folder":"Inbox"}),
        &ctx()
    )
    .is_err());
    // changed uid cannot return a different identity.
    {
        let mail = Arc::new(FakeMail::new([message(1)]));
        let c = Arc::new(Core::new(
            Mail(mail.clone()),
            SqliteStore::in_memory().unwrap(),
            vec![],
        ));
        assert!(call(
            &c,
            "read",
            json!({"key":"missing@fixture","folder":"Inbox"}),
            &ctx()
        )
        .is_err());
        let r = call(
            &c,
            "read",
            json!({"key":"1@fixture","folder":"Inbox"}),
            &ctx(),
        )
        .unwrap();
        assert_eq!(r["untrusted_mail"]["headers"]["key"], "1@fixture");
    }
}
#[test]
fn ignored_incomplete_and_caught_write_errors_remain_incomplete() {
    for caught in [false, true] {
        let mail = Arc::new(FakeMail::new([message(1)]));
        if !caught {
            mail.script(MoveFault::ServiceAfter);
        }
        let c = Arc::new(Core::new(
            Mail(mail),
            SqliteStore::in_memory().unwrap(),
            vec![],
        ));
        let source = if caught {
            "try { await mail.draft({to:'',subject:'bad',body:'bad'}); } catch(e) {} return 'done';"
        } else {
            "await mail.act({action:'archive',keys:['1@fixture'],folder:'Inbox'}); return 'done';"
        };
        let result = run::execute(c, source, &ctx(), false);
        assert_eq!(result.result.unwrap(), "done");
        assert!(result.error.is_none());
        assert!(result.incomplete);
    }
}

#[test]
fn edited_discarded_history_does_not_consume_undo_capacity() {
    let mail = Arc::new(FakeMail::default());
    let c = Arc::new(Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    let result = run::execute(c.clone(), "for(let i=0;i<19;i++) await mail.draft({to:'a@example.test',subject:'draft',body:'body'}); return await mail.send({to:'a@example.test',subject:'send',body:'body'});", &x, false);
    assert!(!result.incomplete);
    let p = result.result.unwrap();
    let id = p["pending_id"].as_str().unwrap();
    let token = c.confirmation_preview("owner", id).unwrap().1;
    let edited = c
        .apply(
            json!({"pending_id":id,"card_token":token,"action":"edit","body":"Edited"}),
            &x,
        )
        .unwrap();
    let id = edited["pending_id"].as_str().unwrap();
    let token = c.confirmation_preview("owner", id).unwrap().1;
    c.apply(
        json!({"pending_id":id,"card_token":token,"action":"discard"}),
        &x,
    )
    .unwrap();
    let result = c
        .act(
            ActInput::Undo {
                set_id: x.set_id.clone(),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(result["incomplete"], false);
    assert!(mail.list("Drafts", 100).unwrap().is_empty());
    assert_eq!(mail.list("Trash", 100).unwrap().len(), 19);
    assert_eq!(
        c.act(ActInput::Undo { set_id: x.set_id }, &ctx()).unwrap()["incomplete"],
        false
    );
    // Sets larger than 20 drafts undo completely without refusal.
    {
        let mail = Arc::new(FakeMail::default());
        let c = Core::new(
            Mail(mail.clone()),
            SqliteStore::in_memory().unwrap(),
            vec![],
        );
        let x = ctx();
        for _ in 0..21 {
            c.draft(draft(), &x).unwrap();
        }
        let undo = c.act(ActInput::Undo { set_id: x.set_id }, &ctx()).unwrap();
        assert_eq!(undo["incomplete"], false, "{undo}");
        assert!(mail.list("Drafts", 100).unwrap().is_empty());
        assert_eq!(mail.list("Trash", 100).unwrap().len(), 21);
    }
}

#[test]
fn irreversible_items_do_not_block_independent_draft_undo() {
    for attendee in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let mail = Arc::new(FakeMail::default());
        let c = Core::new(
            Mail(mail.clone()),
            SqliteStore::open(&path).unwrap(),
            vec![],
        )
        .with_calendar(Box::new(calendar()), "UTC".into());
        let x = ctx();
        c.draft(draft(), &x).unwrap();
        // Ensure the irreversible item precedes the saved draft in the change view.
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute("UPDATE outbox SET at=0", [])
            .unwrap();
        let pending = if attendee {
            let mut e = event();
            e.attendees.push(stagecoach_types::calendar::Attendee {
                address: "mailto:guest@example.test".into(),
                status: None,
            });
            c.calendar_write(
                serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event":e}))
                    .unwrap()
                    .into(),
                &x,
            )
            .map(stagecoach_mcp::registry::CallResult::Calendar)
            .unwrap()
            .into_value()
            .unwrap()
        } else {
            c.send(draft(), &x).unwrap()
        };
        let id = pending["pending_id"].as_str().unwrap();
        let token = c.confirmation_preview("owner", id).unwrap().1;
        assert_eq!(
            c.apply(
                json!({"pending_id":id,"card_token":token,"action":"confirm"}),
                &x
            )
            .unwrap()["state"],
            "confirmed"
        );
        let result = c
            .act(
                ActInput::Undo {
                    set_id: x.set_id.clone(),
                },
                &ctx(),
            )
            .unwrap();
        assert_eq!(result["incomplete"], true);
        assert!(mail.list("Drafts", 100).unwrap().is_empty());
        assert_eq!(mail.list("Trash", 100).unwrap().len(), 1);
        assert_eq!(
            c.act(ActInput::Undo { set_id: x.set_id }, &ctx()).unwrap()["incomplete"],
            true
        );
        assert_eq!(mail.sent().len(), usize::from(!attendee));
    }
}

// ---------------------------------------------------------------- lane W: one undo walk

/// The walk itself: one set holding a move, a calendar change, a saved draft and a prepared
/// send. Newest-first reverses the move, the calendar change and the draft in dependency
/// order, and the prepared send ends discarded — it can no longer be confirmed afterwards.
#[test]
fn one_walk_undoes_a_move_calendar_change_draft_and_discards_a_pending_send() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let mail = Arc::new(FakeMail::new([message(1)]));
    let c = Core::new(
        Mail(mail.clone()),
        SqliteStore::open(&path).unwrap(),
        vec!["Drafts".into()],
    )
    .with_calendar(Box::new(calendar()), "UTC".into());
    let x = ctx();
    // 1. move a mail, 2. calendar change, 3. saved draft, 4. prepared send (newest).
    c.act(
        ActInput::Archive {
            keys: vec!["1@fixture".into()],
            folder: "Inbox".into(),
        },
        &x,
    )
    .unwrap();
    c.calendar_write(
        serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event":event()}))
            .unwrap()
            .into(),
        &x,
    )
    .map(stagecoach_mcp::registry::CallResult::Calendar)
    .unwrap()
    .into_value()
    .unwrap();
    c.draft(draft(), &x).unwrap();
    let pending = c.send(draft(), &x).unwrap();
    let pending_id = pending["pending_id"].as_str().unwrap().to_owned();
    let token = c.confirmation_preview("owner", &pending_id).unwrap().1;
    // The walk.
    let result = c
        .act(
            ActInput::Undo {
                set_id: x.set_id.clone(),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(result["incomplete"], false, "{result}");
    // The mail is back.
    assert!(mail
        .find("Inbox", &MailKey("1@fixture".into()))
        .unwrap()
        .is_some());
    // The calendar change is gone.
    let events = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Events(serde_json::from_value(json!({"calendar":"personal","from":"2026-11-15T00:00:00Z","to":"2026-11-16T00:00:00Z"})).unwrap()))
        .unwrap().into_value().unwrap();
    assert!(events["events"].as_array().unwrap().is_empty());
    // The draft was deleted (moved to Trash).
    assert!(mail.list("Drafts", 100).unwrap().is_empty());
    assert_eq!(mail.list("Trash", 100).unwrap().len(), 1);
    // The prepared send was discarded and can no longer be confirmed, by token or by card.
    let shown = c
        .changes(
            ChangesInput {
                pending_id: Some(pending_id.clone()),
                set_id: Some(x.set_id.clone()),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(shown["items"][0]["state"], json!("discarded"), "{shown}");
    assert!(c
        .apply(
            json!({"pending_id":pending_id,"card_token":token,"action":"confirm"}),
            &x
        )
        .is_err());
    assert!(mail.sent().is_empty());
    // undoing twice is a no op.
    {
        let mail = Arc::new(FakeMail::new([message(1)]));
        let c = Core::new(
            Mail(mail.clone()),
            SqliteStore::in_memory().unwrap(),
            vec![],
        );
        let x = ctx();
        c.act(
            ActInput::Archive {
                keys: vec!["1@fixture".into()],
                folder: "Inbox".into(),
            },
            &x,
        )
        .unwrap();
        let first = c
            .act(
                ActInput::Undo {
                    set_id: x.set_id.clone(),
                },
                &ctx(),
            )
            .unwrap();
        assert_eq!(first["incomplete"], false);
        let drafts_before = mail.list("Trash", 100).unwrap().len();
        let second = c
            .act(
                ActInput::Undo {
                    set_id: x.set_id.clone(),
                },
                &ctx(),
            )
            .unwrap();
        assert_eq!(second["incomplete"], false, "an undone set stays undone");
        assert_eq!(mail.list("Trash", 100).unwrap().len(), drafts_before);
        assert!(mail
            .find("Inbox", &MailKey("1@fixture".into()))
            .unwrap()
            .is_some());
    }
    // undo survives a database reopen.
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let mail = Arc::new(FakeMail::new([message(1)]));
        let x = ctx();
        {
            let c = Core::new(
                Mail(mail.clone()),
                SqliteStore::open(&path).unwrap(),
                vec!["Drafts".into()],
            );
            c.act(
                ActInput::Archive {
                    keys: vec!["1@fixture".into()],
                    folder: "Inbox".into(),
                },
                &x,
            )
            .unwrap();
            c.draft(draft(), &x).unwrap();
        }
        // Reopen: a fresh process would see exactly this state.
        let c = Core::new(
            Mail(mail.clone()),
            SqliteStore::open(&path).unwrap(),
            vec!["Drafts".into()],
        );
        let result = c
            .act(
                ActInput::Undo {
                    set_id: x.set_id.clone(),
                },
                &ctx(),
            )
            .unwrap();
        assert_eq!(result["incomplete"], false, "{result}");
        assert!(mail
            .find("Inbox", &MailKey("1@fixture".into()))
            .unwrap()
            .is_some());
        assert!(mail.list("Drafts", 100).unwrap().is_empty());
        assert_eq!(mail.list("Trash", 100).unwrap().len(), 1);
    }
}

/// An uncertain item in the middle stops the walk: items made after it are still undone
/// (newest-first), the uncertain one and everything older stay untouched.
#[test]
fn an_uncertain_item_in_the_middle_is_reported_and_the_walk_goes_on() {
    let mail = Arc::new(FakeMail::new([message(1), message(2)]));
    let c = Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec![],
    );
    let x = ctx();
    // 1. archive mail 1 (oldest, clean).
    c.act(
        ActInput::Archive {
            keys: vec!["1@fixture".into()],
            folder: "Inbox".into(),
        },
        &x,
    )
    .unwrap();
    // 2. archive mail 2 with a copying backend: the mail ends up in both folders, so the
    //    move is recorded Unverified — an outcome no code may guess.
    mail.script(MoveFault::Copy);
    c.act(
        ActInput::Archive {
            keys: vec!["2@fixture".into()],
            folder: "Inbox".into(),
        },
        &x,
    )
    .unwrap();
    // 3. a saved draft (newest).
    c.draft(draft(), &x).unwrap();
    let result = c
        .act(
            ActInput::Undo {
                set_id: x.set_id.clone(),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(result["incomplete"], true, "{result}");
    // The newest item (the draft) was undone before the walk reached the uncertain move.
    assert!(
        mail.list("Drafts", 100).unwrap().is_empty(),
        "the draft is deleted: newest items are undone first"
    );
    assert_eq!(mail.list("Trash", 100).unwrap().len(), 1);
    // The uncertain move is reported and left exactly as it is; the older, independent
    // move of another mail is still reversed.
    assert!(mail
        .find("Inbox", &MailKey("2@fixture".into()))
        .unwrap()
        .is_some());
    assert!(mail
        .find("Archive", &MailKey("2@fixture".into()))
        .unwrap()
        .is_some());
    assert!(
        mail.find("Inbox", &MailKey("1@fixture".into()))
            .unwrap()
            .is_some(),
        "mail 1 is back: the walk went past the uncertain move"
    );
    assert!(mail
        .find("Archive", &MailKey("1@fixture".into()))
        .unwrap()
        .is_none());
    // The walk's words reach the model in this call's own words, both channels — naming
    // the blocking item and the set that holds it, which is not this call's own set.
    let note = result["undo_note"].as_str().unwrap_or_default();
    assert!(note.contains("unverified"), "{result}");
    assert!(
        note.contains("2@fixture"),
        "the note must name the blocking mail: {note}"
    );
    assert!(
        !note.contains("1@fixture"),
        "a reversed item is not in the note: {note}"
    );
    assert!(
        note.contains(&x.set_id),
        "the note must name the set that holds the blocking item: {note}"
    );
    assert!(
        note.contains(&format!("changes({{set_id:{:?}", x.set_id)),
        "the note must carry a ready-to-use continuation: {note}"
    );
    assert_eq!(result["undo_stop"], json!(x.set_id));
    let f = stagecoach_mcp::registry::registry()
        .into_iter()
        .find(|f| f.name == "act")
        .unwrap();
    let outcome = f.outcome_scoped(
        &json!({"action":"undo","set_id":x.set_id}),
        fixture_result(f.name, result.clone()).unwrap(),
        &c.output_scope(&x.subject),
    );
    assert!(outcome.is_ok());
    assert!(
        outcome.unwrap().content("act").contains("unverified"),
        "the reason must be in the model-facing content"
    );
    // A walk that hits its uncertain item first still says so, and reverses what is after.
    {
        let mail = Arc::new(FakeMail::new([message(1), message(2)]));
        let c = Core::new(
            Mail(mail.clone()),
            SqliteStore::in_memory().unwrap(),
            vec![],
        );
        let x = ctx();
        c.act(
            ActInput::Archive {
                keys: vec!["1@fixture".into()],
                folder: "Inbox".into(),
            },
            &x,
        )
        .unwrap();
        // The newest item is an unverified move.
        mail.script(MoveFault::Copy);
        c.act(
            ActInput::Archive {
                keys: vec!["2@fixture".into()],
                folder: "Inbox".into(),
            },
            &x,
        )
        .unwrap();
        let result = c
            .act(
                ActInput::Undo {
                    set_id: x.set_id.clone(),
                },
                &ctx(),
            )
            .unwrap();
        assert_eq!(result["incomplete"], true, "{result}");
        // This call's own set holds the reversal of the older move; the uncertain one is
        // named with the ready continuation into the set that holds it.
        assert_eq!(result["changes"].as_array().unwrap().len(), 1);
        let note = result["undo_note"].as_str().unwrap_or_default();
        assert!(
            note.contains("2@fixture"),
            "the note names the blocking mail, not only a generic state: {note}"
        );
        assert!(
            note.contains(&format!("changes({{set_id:{:?}", x.set_id)),
            "the note carries the ready continuation into the set that holds it: {note}"
        );
        assert!(mail
            .find("Inbox", &MailKey("1@fixture".into()))
            .unwrap()
            .is_some());
    }
}

/// A mail moved twice is one dependency chain: when the newer move cannot come back, the
/// older one is left alone and said so, while every other mail in the set still reverses.
#[test]
fn resilient_undo_skips_the_rows_that_depend_on_a_blocked_mail_and_reverses_the_rest() {
    let mail = Arc::new(FakeMail::new([message(1), message(2), message(3)]));
    let c = Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec!["Work".into()],
    );
    let x = ctx();
    for key in ["1@fixture", "2@fixture", "3@fixture"] {
        c.act(
            ActInput::Archive {
                keys: vec![key.into()],
                folder: "Inbox".into(),
            },
            &x,
        )
        .unwrap();
    }
    // Mail 1 goes on to Work (newer than the other archives), then a draft is saved.
    c.act(
        ActInput::Move {
            keys: vec!["1@fixture".into()],
            folder: "Archive".into(),
            to: "Work".into(),
        },
        &x,
    )
    .unwrap();
    c.draft(draft(), &x).unwrap();
    // Mail 1 is no longer in Work and mail 3 no longer in Archive: both reversals of
    // their newest moves are refused, and mail 1's older move depends on the refused one.
    let drifted = mail
        .find("Work", &MailKey("1@fixture".into()))
        .unwrap()
        .unwrap();
    mail.remove(&drifted);
    let drifted = mail
        .find("Archive", &MailKey("3@fixture".into()))
        .unwrap()
        .unwrap();
    mail.remove(&drifted);
    let result = c
        .act(
            ActInput::Undo {
                set_id: x.set_id.clone(),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(result["incomplete"], true, "{result}");
    assert!(mail.list("Drafts", 100).unwrap().is_empty());
    assert!(
        mail.find("Inbox", &MailKey("2@fixture".into()))
            .unwrap()
            .is_some(),
        "mail 2 is independent and comes back"
    );
    assert!(
        mail.find("Archive", &MailKey("1@fixture".into()))
            .unwrap()
            .is_none(),
        "mail 1's older move was not reversed: its newer one was refused"
    );
    let note = result["undo_note"].as_str().unwrap();
    assert!(
        note.contains("mail 1@fixture could not be moved back"),
        "{note}"
    );
    assert!(
        note.contains("mail 3@fixture could not be moved back"),
        "{note}"
    );
    assert!(
        note.contains("skipped mail 1@fixture: a newer change to it could not be reversed"),
        "{note}"
    );
    assert!(!note.contains("2@fixture"), "{note}");
    assert_eq!(note.matches("could not be moved back").count(), 2, "{note}");
    // This call's own set holds the executed reversal and the journaled refusals; the
    // skipped older move of mail 1 has no row, exactly because nothing was attempted.
    let changes = result["changes"].as_array().unwrap();
    let state_of = |key: &str| {
        changes
            .iter()
            .find(|c| c["key"] == key)
            .map(|c| c["state"].as_str().unwrap().to_owned())
    };
    assert_eq!(state_of("2@fixture").as_deref(), Some("executed"));
    assert_eq!(state_of("3@fixture").as_deref(), Some("rejected"));
    assert_eq!(state_of("1@fixture").as_deref(), Some("rejected"));
    assert_eq!(
        changes
            .iter()
            .filter(|c| c["key"] == "1@fixture" && c["from"] == "Archive")
            .count(),
        0,
        "the older move of mail 1 was not attempted"
    );
    assert!(!c
        .store()
        .is_hands_off(&MailKey("1@fixture".into()))
        .unwrap());
    assert!(c
        .store()
        .is_hands_off(&MailKey("3@fixture".into()))
        .unwrap());
    // The refused reversals are journaled rows in this call's own set: three rows in all.
    assert_eq!(changes.len(), 3);
    // The second undo of the same set changes nothing more: the skipped row is still
    // dependent on a refused one, and the independent rows are history.
    let again = c
        .act(
            ActInput::Undo {
                set_id: x.set_id.clone(),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(again["incomplete"], true, "{again}");
    assert!(again["undo_note"]
        .as_str()
        .unwrap()
        .contains("skipped mail 1@fixture"));
}

/// A calendar object edited twice is one dependency chain like a moved mail: when the
/// newer change is refused, the older one on the same object waits, and other objects
/// on the same calendar still reverse.
#[test]
fn resilient_undo_skips_older_changes_of_a_calendar_object_whose_newer_change_was_refused() {
    let mail = Arc::new(FakeMail::default());
    let cal = Arc::new(SharedCalendar::new(vec![
        stagecoach_types::calendar::Calendar {
            id: "personal".into(),
            name: "Personal".into(),
            timezone: Some("UTC".into()),
            components: None,
        },
    ]));
    let c = Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )
    .with_calendar(Box::new(SharedCalendar(cal.0.clone())), "UTC".into());
    let x = ctx();
    let mut a = event();
    a.uid = "a".into();
    let mut b = event();
    b.uid = "b".into();
    for e in [&a, &b] {
        c.calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event": e}))
                .unwrap()
                .into(),
            &x,
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .unwrap();
    }
    // The newest change edits B.
    let created_b = c
        .store()
        .calendar_changes()
        .unwrap()
        .into_iter()
        .find(|ch| ch.proposed.as_ref().is_some_and(|s| s.event.uid == "b"))
        .unwrap();
    // The applied object, at the revision the server gave it.
    let applied_b = match &created_b.mutation {
        Some(stagecoach_types::calendar::CalendarMutation::Applied { event: Some(e), .. }) => {
            e.clone()
        }
        other => panic!("{other:?}"),
    };
    let revision = applied_b.revision.clone().unwrap();
    let mut edited = applied_b.clone();
    edited.title = "Edited B".into();
    c.calendar_write(
        serde_json::from_value::<stagecoach_mcp::calendar::UpdateInput>(
            json!({"event": edited, "expected_revision": revision}),
        )
        .unwrap()
        .into(),
        &x,
    )
    .map(stagecoach_mcp::registry::CallResult::Calendar)
    .unwrap();
    // The first write the walk attempts — the reversal of the edit — is refused by the
    // server (a phone changed the object meanwhile).
    *cal.0.lock().unwrap().next_mutation.borrow_mut() = Some(Err(
        stagecoach_types::calendar::CalendarError::Conflict("phone".into()),
    ));
    let result = c
        .act(
            ActInput::Undo {
                set_id: x.set_id.clone(),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(result["incomplete"], true, "{result}");
    let note = result["undo_note"].as_str().unwrap();
    assert!(
        note.contains("the calendar change to calendar Edited B could not be undone"),
        "{note}"
    );
    assert!(
        note.contains("skipped calendar Event: a newer change to it could not be reversed"),
        "the create of B (still titled Event in its own row) waits on its refused edit: {note}"
    );
    assert_eq!(note.matches("could not be").count(), 2, "{note}");
    let titles: Vec<_> = stagecoach_types::calendar::CalendarBackend::events(
        &*cal.0.lock().unwrap(),
        "personal",
        "2026-01-01T00:00:00Z",
        "2027-01-01T00:00:00Z",
    )
    .unwrap()
    .into_iter()
    .map(|e| e.title)
    .collect();
    assert_eq!(titles, vec!["Edited B"], "A is gone, B keeps its edit");
    let changes = c.store().calendar_changes().unwrap();
    let a_create = changes
        .iter()
        .find(|ch| ch.proposed.as_ref().is_some_and(|s| s.event.uid == "a"))
        .unwrap();
    let b_create = changes.iter().find(|ch| ch.id == created_b.id).unwrap();
    assert!(a_create.undone_by.is_some());
    assert!(b_create.undone_by.is_none());
}

/// A batch of five where sync already moved one: four archive, one is skipped, and the call
/// is a success (refused/skipped items never stop a batch; only uncertainty does).
#[test]
fn archive_of_five_where_sync_already_moved_one() {
    let mut moved = message(5);
    moved.envelope.at.folder = "Archive".into();
    let mail = FakeMail::new([message(1), message(2), message(3), message(4), moved]);
    let c = Arc::new(Core::new(
        Mail(Arc::new(mail)),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    let result = c
        .act(
            ActInput::Archive {
                keys: vec![
                    "1@fixture".into(),
                    "2@fixture".into(),
                    "3@fixture".into(),
                    "4@fixture".into(),
                    "5@fixture".into(),
                ],
                folder: "Inbox".into(),
            },
            &x,
        )
        .unwrap();
    let states: Vec<_> = result["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["key"].as_str().unwrap(),
                row["outcome"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(states.len(), 5, "{result}");
    for (key, outcome) in &states {
        if *key == "5@fixture" {
            // Already moved by sync: nothing to do. It is `done` (the mail is where the
            // person asked) or `skipped` (absent from the planned source) — either way it
            // did not stop the batch, and the reason belongs to this call only.
            assert!(
                *outcome == "done" || *outcome == "skipped",
                "the already-moved mail must not stop the batch: {result}"
            );
        } else {
            assert_eq!(*outcome, "done", "{result}");
        }
    }
}

/// Review P1: undoing a set whose own reversal never finished must not read as success.
/// Set A archives a mail; undoing A in set B hits a copying backend, so B holds an
/// Unverified reversal and the mail sits in both folders. Undoing B stops with the mail's
/// identity and the set to inspect — it does not return an empty, "complete" result.
#[test]
fn undoing_a_failed_undo_set_reports_the_uncertain_reversal() {
    let mail = Arc::new(FakeMail::new([message(1)]));
    let c = Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec![],
    );
    let a = ctx();
    let b = ctx();
    c.act(
        ActInput::Archive {
            keys: vec!["1@fixture".into()],
            folder: "Inbox".into(),
        },
        &a,
    )
    .unwrap();
    mail.script(MoveFault::Copy);
    let failed = c
        .act(
            ActInput::Undo {
                set_id: a.set_id.clone(),
            },
            &b,
        )
        .unwrap();
    assert_eq!(failed["incomplete"], true);
    // The mail is in both folders: nothing may claim it is anywhere in particular.
    assert!(mail
        .find("Inbox", &MailKey("1@fixture".into()))
        .unwrap()
        .is_some());
    assert!(mail
        .find("Archive", &MailKey("1@fixture".into()))
        .unwrap()
        .is_some());
    // Undoing the failed undo set.
    let retry = c
        .act(
            ActInput::Undo {
                set_id: b.set_id.clone(),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(retry["incomplete"], true, "{retry}");
    let note = retry["undo_note"].as_str().unwrap_or_default();
    assert!(
        note.contains("1@fixture"),
        "the note names the unresolved mail: {note}"
    );
    assert!(
        note.contains(&b.set_id),
        "the note names the set that holds the reversal: {note}"
    );
    // Nothing was "moved back" on a guess: the mail is still in both folders.
    assert!(mail
        .find("Inbox", &MailKey("1@fixture".into()))
        .unwrap()
        .is_some());
    assert!(mail
        .find("Archive", &MailKey("1@fixture".into()))
        .unwrap()
        .is_some());
}

/// Review coverage note: an undo walk interrupted mid-way (its first backend write lost
/// the connection after taking effect) and then resumed in a fresh process. The walk
/// settles the interrupted item's outcome from durable state, does nothing twice, and
/// finishes the rest.
#[test]
fn an_interrupted_mixed_kind_undo_resumes_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let mail = Arc::new(FakeMail::new([message(1)]));
    let x = ctx();
    {
        let c = Core::new(
            Mail(mail.clone()),
            SqliteStore::open(&path).unwrap(),
            vec!["Drafts".into()],
        );
        // Oldest to newest: a move, a saved draft, a prepared send.
        c.act(
            ActInput::Archive {
                keys: vec!["1@fixture".into()],
                folder: "Inbox".into(),
            },
            &x,
        )
        .unwrap();
        c.draft(draft(), &x).unwrap();
        c.send(draft(), &x).unwrap();
    }
    // First undo attempt: the newest item (the prepared send) is discarded, then the
    // draft deletion loses its connection after the draft moved to Trash. The process
    // ends with the deletion recorded as `deleting`.
    {
        let c = Core::new(
            Mail(mail.clone()),
            SqliteStore::open(&path).unwrap(),
            vec!["Drafts".into()],
        );
        mail.script(MoveFault::ServiceAfter);
        let partial = c
            .act(
                ActInput::Undo {
                    set_id: x.set_id.clone(),
                },
                &ctx(),
            )
            .unwrap();
        assert_eq!(partial["incomplete"], true, "{partial}");
        assert!(mail.sent().is_empty(), "the prepared send was discarded");
        // The draft did reach Trash; the record of its deletion never finished.
        assert!(mail.list("Drafts", 100).unwrap().is_empty());
        assert_eq!(mail.list("Trash", 100).unwrap().len(), 1);
        assert!(
            partial["undo_note"]
                .as_str()
                .is_some_and(|n| n.contains("unverified")),
            "{partial}"
        );
    }
    // The walk went on past the uncertain deletion: the move of another mail is independent
    // of the draft and came back in the same attempt.
    assert!(mail
        .find("Inbox", &MailKey("1@fixture".into()))
        .unwrap()
        .is_some());
    assert!(mail
        .find("Archive", &MailKey("1@fixture".into()))
        .unwrap()
        .is_none());
    // A fresh process resumes. The interrupted deletion is uncertain: it is history to
    // inspect, never a write to replay, so the walk reports it again and changes nothing.
    let c = Core::new(
        Mail(mail.clone()),
        SqliteStore::open(&path).unwrap(),
        vec!["Drafts".into()],
    );
    let result = c
        .act(
            ActInput::Undo {
                set_id: x.set_id.clone(),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(result["incomplete"], true, "{result}");
    let note = result["undo_note"].as_str().unwrap();
    assert!(note.contains("unverified"), "{result}");
    assert!(!note.contains("1@fixture"), "{note}");
    assert_eq!(result["changes"].as_array().unwrap().len(), 0, "{result}");
    // And nothing was settled twice: one draft in Trash, nothing sent, no second discard.
    assert_eq!(mail.list("Trash", 100).unwrap().len(), 1);
    assert!(mail.sent().is_empty());
}

/// Review round 2, P1: an edit paused between its claim and its replacement insert must not
/// be able to land a fresh confirmable send in a set that an undo walk has since reported
/// undone. Two Core instances share one SQLite database; a barrier holds the edit at the
/// exact window the review described.
#[test]
fn an_in_flight_edit_cannot_recreate_a_confirmable_send_after_set_undo() {
    use stagecoach_types::anyhow_free::{Result, StoreError};
    use std::sync::Arc;

    /// A gate the main thread opens when the undo walk has finished.
    #[derive(Default)]
    struct Gate {
        held: std::sync::Mutex<bool>,
        open: std::sync::Condvar,
        here: std::sync::Mutex<bool>,
        reached: std::sync::Condvar,
    }
    impl Gate {
        /// The paused thread is at the gate.
        fn arrive(&self) {
            *self.here.lock().unwrap() = true;
            self.reached.notify_all();
        }
        fn wait_arrived(&self) {
            let mut here = self.here.lock().unwrap();
            while !*here {
                here = self.reached.wait(here).unwrap();
            }
        }
        fn release(&self) {
            *self.held.lock().unwrap() = true;
            self.open.notify_all();
        }
        fn wait_open(&self) {
            let mut held = self.held.lock().unwrap();
            while !*held {
                held = self.open.wait(held).unwrap();
            }
        }
    }
    /// Pause the edit immediately before its atomic database operation.
    struct PausingStore {
        inner: stagecoach_store::SqliteStore,
        pause_before: Arc<std::sync::Mutex<Option<String>>>,
        gate: Arc<Gate>,
        /// Runs once, right after the first set snapshot is read: another connection acting
        /// between an undo walk's snapshot and its reversals.
        after_snapshot: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }
    impl stagecoach_types::Store for PausingStore {
        fn matter_deliveries(
            &self,
        ) -> stagecoach_types::anyhow_free::Result<Vec<matter::Delivery>> {
            self.inner.matter_deliveries()
        }
        fn claim_matter_delivery(
            &self,
            id: &str,
            space: &str,
        ) -> stagecoach_types::anyhow_free::Result<bool> {
            self.inner.claim_matter_delivery(id, space)
        }
        fn finish_matter_delivery(
            &self,
            delivery: &matter::Delivery,
            space: &str,
            pointer: &str,
        ) -> stagecoach_types::anyhow_free::Result<()> {
            self.inner.finish_matter_delivery(delivery, space, pointer)
        }
        fn publish_judgment(
            &self,
            verdict: &Verdict,
            input: Option<&Message>,
        ) -> stagecoach_types::anyhow_free::Result<()> {
            self.inner.publish_judgment(verdict, input)
        }
        fn matter_mail_location(
            &self,
            key: &MailKey,
        ) -> stagecoach_types::anyhow_free::Result<Option<MoveRecord>> {
            self.inner.matter_mail_location(key)
        }
        fn matter_inputs(&self) -> stagecoach_types::anyhow_free::Result<Vec<MatterInput>> {
            self.inner.matter_inputs()
        }
        fn finish_matter_mail(&self, key: &MailKey) -> stagecoach_types::anyhow_free::Result<()> {
            self.inner.finish_matter_mail(key)
        }
        fn commit_matter_changes(
            &self,
            uid: &str,
            record: Option<&matter::Record>,
            change: &calendar::CalendarChange,
            settled: &[i64],
        ) -> stagecoach_types::anyhow_free::Result<calendar::CalendarChange> {
            self.inner
                .commit_matter_changes(uid, record, change, settled)
        }
        fn matters(&self) -> stagecoach_types::anyhow_free::Result<Vec<matter::Record>> {
            self.inner.matters()
        }
        fn matter(
            &self,
            uid: &str,
        ) -> stagecoach_types::anyhow_free::Result<Option<matter::Record>> {
            self.inner.matter(uid)
        }
        fn matter_census(&self) -> stagecoach_types::anyhow_free::Result<matter::MatterCensus> {
            self.inner.matter_census()
        }
        fn publish_matter_census(
            &self,
            records: &[matter::Record],
            calendars: &std::collections::BTreeSet<String>,
        ) -> stagecoach_types::anyhow_free::Result<()> {
            self.inner.publish_matter_census(records, calendars)
        }
        fn confirm_matter_step(
            &self,
            change: &calendar::CalendarChange,
        ) -> stagecoach_types::anyhow_free::Result<()> {
            self.inner.confirm_matter_step(change)
        }
        fn mem_lock(&self) -> stagecoach_types::anyhow_free::Result<Box<dyn Send>> {
            self.inner.mem_lock()
        }
        fn changes(
            &self,
            set_id: Option<&str>,
            subject: &str,
        ) -> Result<Vec<stagecoach_types::ChangeRecord>> {
            let rows = self.inner.changes(set_id, subject)?;
            if set_id.is_some() {
                if let Some(hook) = self.after_snapshot.lock().unwrap().take() {
                    hook();
                }
            }
            Ok(rows)
        }
        fn pending_outbox(
            &self,
            set_id: Option<&str>,
            subject: &str,
            now: i64,
        ) -> Result<Vec<stagecoach_types::PendingOutbox>> {
            self.inner.pending_outbox(set_id, subject, now)
        }
        fn recent_set_summaries(
            &self,
            subject: &str,
        ) -> Result<Vec<stagecoach_types::RecentSetSummary>> {
            self.inner.recent_set_summaries(subject)
        }
        fn set_move_status(&self, set_id: &str) -> Result<stagecoach_types::SetMoveStatus> {
            self.inner.set_move_status(set_id)
        }
        fn sent_header(
            &self,
            key: &stagecoach_types::MailKey,
        ) -> Result<Option<stagecoach_types::Message>> {
            self.inner.sent_header(key)
        }
        fn cache_sent_header(&self, header: &stagecoach_types::Message) -> Result<()> {
            self.inner.cache_sent_header(header)
        }
        fn cache_sent_headers(&self, headers: &[stagecoach_types::Message]) -> Result<()> {
            self.inner.cache_sent_headers(headers)
        }
        fn has_sent_receipt(&self, uid: &str, key: &stagecoach_types::MailKey) -> Result<bool> {
            self.inner.has_sent_receipt(uid, key)
        }
        fn close_set(&self, set: &str, subject: &str, at: i64) -> Result<()> {
            self.inner.close_set(set, subject, at)
        }
        fn set_is_closed(&self, set: &str) -> Result<bool> {
            self.inner.set_is_closed(set)
        }
        fn insert_outbox(&self, record: &stagecoach_types::OutboxRecord) -> Result<()> {
            self.inner.insert_outbox(record)
        }
        fn replace_pending_mail(
            &self,
            original: &str,
            token_hash: &[u8],
            now: i64,
            record: &stagecoach_types::OutboxRecord,
        ) -> Result<()> {
            let pause = self.pause_before.lock().unwrap().take();
            if pause.as_deref() == Some(record.set_id.as_str())
                && record.state == stagecoach_types::OutboxState::Pending
            {
                // Allow undo to close the set before the edit transaction begins.
                self.gate.arrive();
                self.gate.wait_open();
            }
            self.inner
                .replace_pending_mail(original, token_hash, now, record)
        }
        fn outbox(&self, id: &str) -> Result<Option<stagecoach_types::OutboxRecord>> {
            self.inner.outbox(id)
        }
        fn list_outbox(
            &self,
            set_id: Option<&str>,
            subject: &str,
        ) -> Result<Vec<stagecoach_types::OutboxRecord>> {
            self.inner.list_outbox(set_id, subject)
        }
        fn claim_outbox(
            &self,
            id: &str,
            subject: &str,
            token_hash: &[u8],
            now: i64,
            state: stagecoach_types::OutboxState,
        ) -> Result<bool> {
            self.inner.claim_outbox(id, subject, token_hash, now, state)
        }
        fn finish_outbox(
            &self,
            id: &str,
            expected: stagecoach_types::OutboxState,
            state: stagecoach_types::OutboxState,
            backend_id: Option<&str>,
            result: Option<&str>,
        ) -> Result<()> {
            self.inner
                .finish_outbox(id, expected, state, backend_id, result)
        }
        fn begin_calendar(
            &self,
            change: &stagecoach_types::calendar::CalendarChange,
        ) -> Result<i64> {
            self.inner.begin_calendar(change)
        }
        fn finish_calendar(
            &self,
            change: &stagecoach_types::calendar::CalendarChange,
        ) -> Result<()> {
            self.inner.finish_calendar(change)
        }
        fn calendar_change(
            &self,
            id: i64,
        ) -> Result<Option<stagecoach_types::calendar::CalendarChange>> {
            self.inner.calendar_change(id)
        }
        fn calendar_changes(&self) -> Result<Vec<stagecoach_types::calendar::CalendarChange>> {
            self.inner.calendar_changes()
        }
        fn pending_calendar_changes(
            &self,
        ) -> Result<Vec<stagecoach_types::calendar::CalendarChange>> {
            self.inner.pending_calendar_changes()
        }
        fn calendar_changes_in_set_after(
            &self,
            set_id: &str,
            after_id: i64,
        ) -> Result<Vec<stagecoach_types::calendar::CalendarChange>> {
            self.inner.calendar_changes_in_set_after(set_id, after_id)
        }
        fn latest_calendar_create(
            &self,
            calendar: &str,
            uid: &str,
        ) -> Result<Option<stagecoach_types::calendar::CalendarChange>> {
            self.inner.latest_calendar_create(calendar, uid)
        }
        fn calendar_changes_by_ids(
            &self,
            ids: &[i64],
        ) -> Result<Vec<stagecoach_types::calendar::CalendarChange>> {
            self.inner.calendar_changes_by_ids(ids)
        }
        fn transfer_calendar_changes(
            &self,
        ) -> Result<Vec<stagecoach_types::calendar::CalendarChange>> {
            self.inner.transfer_calendar_changes()
        }
        fn committed_matter_step_ids(
            &self,
            step_ids: &[i64],
        ) -> Result<std::collections::BTreeSet<i64>> {
            self.inner.committed_matter_step_ids(step_ids)
        }
        fn reversed_calendar_change_ids(
            &self,
            ids: &[i64],
        ) -> Result<std::collections::BTreeSet<i64>> {
            self.inner.reversed_calendar_change_ids(ids)
        }
        fn matter_history_calendar_changes(
            &self,
            revisions: &[stagecoach_types::calendar::TodoRevision],
        ) -> Result<Vec<stagecoach_types::calendar::CalendarChange>> {
            self.inner.matter_history_calendar_changes(revisions)
        }
        fn get_setting(&self, key: &str) -> Result<Option<String>> {
            self.inner.get_setting(key)
        }
        fn put_setting(&self, key: &str, value: &str) -> Result<()> {
            self.inner.put_setting(key, value)
        }
        fn verdict(&self, key: &MailKey) -> Result<Option<Verdict>> {
            self.inner.verdict(key)
        }
        fn verdicts(
            &self,
            keys: &[MailKey],
        ) -> Result<std::collections::HashMap<MailKey, Verdict>> {
            self.inner.verdicts(keys)
        }
        fn put_verdict(&self, v: &Verdict) -> Result<()> {
            self.inner.put_verdict(v)
        }
        fn unjudgeable(&self) -> Result<Vec<Verdict>> {
            self.inner.unjudgeable()
        }
        fn begin_move(
            &self,
            intent: stagecoach_types::MoveIntent<'_>,
            reverses: Option<i64>,
        ) -> Result<i64> {
            self.inner.begin_move(intent, reverses)
        }
        fn finish_move(&self, id: i64, state: MoveState) -> Result<()> {
            self.inner.finish_move(id, state)
        }
        fn open_intents(&self) -> Result<Vec<MoveRecord>> {
            self.inner.open_intents()
        }
        fn get_move(&self, id: i64) -> Result<Option<MoveRecord>> {
            self.inner.get_move(id)
        }
        fn last_move(&self, key: &MailKey) -> Result<Option<MoveRecord>> {
            self.inner.last_move(key)
        }
        fn record_rejected(&self, intent: stagecoach_types::MoveIntent<'_>) -> Result<i64> {
            self.inner.record_rejected(intent)
        }
        fn recent_moves(&self, limit: usize) -> Result<Vec<MoveRecord>> {
            self.inner.recent_moves(limit)
        }
        fn set_hands_off(&self, key: &MailKey, at: i64) -> Result<()> {
            self.inner.set_hands_off(key, at)
        }
        fn is_hands_off(&self, key: &MailKey) -> Result<bool> {
            self.inner.is_hands_off(key)
        }
        fn hands_off_keys(&self, keys: &[MailKey]) -> Result<std::collections::HashSet<MailKey>> {
            self.inner.hands_off_keys(keys)
        }
        fn recent_corrections(&self, k: usize) -> Result<Vec<Correction>> {
            self.inner.recent_corrections(k)
        }
        fn lock(&self) -> Result<Box<dyn Send>> {
            self.inner.lock()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let mail = Arc::new(FakeMail::default());
    let x = ctx();
    // Set S: a saved draft and a pending send.
    {
        let c = Core::new(
            Mail(mail.clone()),
            stagecoach_store::SqliteStore::open(&path).unwrap(),
            vec![],
        );
        c.draft(draft(), &x).unwrap();
        c.send(draft(), &x).unwrap();
    }
    let pending_id = {
        let c = Core::new(
            Mail(mail.clone()),
            stagecoach_store::SqliteStore::open(&path).unwrap(),
            vec![],
        );
        let rows = c.changes(ChangesInput::default(), &x).unwrap();
        rows["pending"][0]["pending_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let token = {
        let c = Core::new(
            Mail(mail.clone()),
            stagecoach_store::SqliteStore::open(&path).unwrap(),
            vec![],
        );
        c.confirmation_preview("owner", &pending_id).unwrap().1
    };

    // Connection A pauses before replacing the pending send.
    let gate = Arc::new(Gate::default());
    let pause_before = Arc::new(std::sync::Mutex::new(Some(x.set_id.clone())));
    let edit_store = PausingStore {
        inner: stagecoach_store::SqliteStore::open(&path).unwrap(),
        pause_before: pause_before.clone(),
        gate: gate.clone(),
        after_snapshot: Default::default(),
    };
    let edit_mail = mail.clone();
    let edit_set = x.set_id.clone();
    let edit_ctx = ctx();
    let editor = std::thread::spawn(move || {
        let c = Core::new(Mail(edit_mail), edit_store, vec![]);
        c.apply(
            json!({"pending_id":pending_id,"card_token":token,"action":"edit","body":"Edited"}),
            &edit_ctx,
        )
        .map(|v| v["pending_id"].as_str().map(str::to_owned))
        .map_err(|e| e.to_string())
    });

    // Connection B closes the set and discards the original send.
    gate.wait_arrived();
    let walk = {
        let c = Core::new(
            Mail(mail.clone()),
            stagecoach_store::SqliteStore::open(&path).unwrap(),
            vec![],
        );
        c.act(ActInput::Undo { set_id: edit_set }, &ctx()).unwrap()
    };
    assert_eq!(walk["incomplete"], false, "{walk}");
    // The draft was deleted and the send discarded by the walk.
    assert!(mail.list("Drafts", 100).unwrap().is_empty());
    assert_eq!(mail.list("Trash", 100).unwrap().len(), 1);
    assert!(mail.sent().is_empty());

    // The walk is done and reported success. Only now does the edit resume and try to
    // insert its replacement pending row.
    gate.release();
    let replacement = editor.join().unwrap().unwrap_err();
    assert!(
        replacement.contains("an undo of change set"),
        "the store must refuse a new confirmable row in an undone set: {replacement}"
    );
    // No confirmable send exists anywhere: not the old row, not a replacement.
    let c = Core::new(
        Mail(mail.clone()),
        stagecoach_store::SqliteStore::open(&path).unwrap(),
        vec![],
    );
    let rows = c.changes(ChangesInput::default(), &x).unwrap();
    assert!(
        rows["pending"].as_array().is_none_or(|p| p.is_empty()),
        "no pending row may remain: {rows}"
    );
    assert!(mail.sent().is_empty());

    // Review round 3, P2: another connection settles a pending send between the walk's
    // snapshot and its discard. The send is safely discarded, so the walk goes on (the
    // older draft is still deleted) instead of failing on the refused second discard.
    let dir2 = tempfile::tempdir().unwrap();
    let path2 = dir2.path().join("db");
    let mail2 = Arc::new(FakeMail::default());
    let y = ctx();
    let (pending2, token2) = {
        let c = Core::new(
            Mail(mail2.clone()),
            stagecoach_store::SqliteStore::open(&path2).unwrap(),
            vec![],
        );
        c.draft(draft(), &y).unwrap();
        let p = c.send(draft(), &y).unwrap()["pending_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let t = c.confirmation_preview("owner", &p).unwrap().1;
        (p, t)
    };
    let (other_mail, other_path, other_ctx) = (mail2.clone(), path2.clone(), ctx());
    let racing = PausingStore {
        inner: stagecoach_store::SqliteStore::open(&path2).unwrap(),
        pause_before: Default::default(),
        gate: Default::default(),
        after_snapshot: std::sync::Mutex::new(Some(Box::new(move || {
            let c = Core::new(
                Mail(other_mail),
                stagecoach_store::SqliteStore::open(&other_path).unwrap(),
                vec![],
            );
            c.apply(
                json!({"pending_id":pending2,"card_token":token2,"action":"discard"}),
                &other_ctx,
            )
            .unwrap();
        }))),
    };
    let walk = Core::new(Mail(mail2.clone()), racing, vec![])
        .act(
            ActInput::Undo {
                set_id: y.set_id.clone(),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(walk["incomplete"], false, "{walk}");
    assert!(
        mail2.list("Drafts", 100).unwrap().is_empty(),
        "the older draft is still undone"
    );
    assert!(mail2.sent().is_empty());
    let _ = StoreError as fn(String) -> StoreError;
}

/// Review round 2, P2: a clipped undo note must carry a recovery path, and the blocking
/// item's identity (the set to inspect) must survive the clip. Through Core and the final
/// renderer, with a 200-character durable mail key — the reviewer's exact scenario.
#[test]
fn a_clipped_undo_note_keeps_its_identity_and_recovers_whole() {
    let mut m1 = message(1);
    m1.envelope.key.0 = "k".repeat(200);
    let mut m2 = message(2);
    m2.envelope.key.0 = "k2".repeat(200);
    let (key1, key2) = (m1.envelope.key.0.clone(), m2.envelope.key.0.clone());
    let mail = Arc::new(FakeMail::new([m1, m2]));
    let c = Arc::new(Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    c.act(
        ActInput::Archive {
            keys: vec![key1],
            folder: "Inbox".into(),
        },
        &x,
    )
    .unwrap();
    // The newest item is an unverified move: its mail sits in both folders.
    mail.script(MoveFault::Copy);
    c.act(
        ActInput::Archive {
            keys: vec![key2],
            folder: "Inbox".into(),
        },
        &x,
    )
    .unwrap();
    let undo_ctx = ctx();
    let raw = c
        .act(
            ActInput::Undo {
                set_id: x.set_id.clone(),
            },
            &undo_ctx,
        )
        .unwrap();
    let scope = c.output_scope(&undo_ctx.subject);
    let whole_note = raw["undo_note"].as_str().unwrap().to_owned();
    // 160 bytes is the display budget the note is clipped to (output::DISPLAY).
    assert!(
        whole_note.len() > 160,
        "fixture must exceed the clip budget"
    );
    let out = support::render_scoped("act", &json!({}), raw, &scope).unwrap();
    let v = serde_json::to_value(&out).unwrap();
    // The note's prose is clipped…
    let shown = v["undo_note"].as_str().unwrap();
    assert!(shown.ends_with('…'), "{shown}");
    // …so the response must say so and provide the recovery, and the identity survives
    // unclipped as a ready call.
    assert_eq!(v["truncated"], true, "{v}");
    let next = v["details"].as_object().expect("recovery continuation");
    assert_eq!(next["tool"], "changes");
    let undo_next = v["undo_next"].as_object().expect("unclipped identity");
    assert_eq!(undo_next["tool"], "changes");
    assert_eq!(
        undo_next["args"]["set_id"].as_str(),
        Some(x.set_id.as_str())
    );
    // The continuation returns the whole note, exactly.
    let resolution = stagecoach_mcp::output::resolve(
        "changes",
        &json!({"_page": next["args"]["_page"]}),
        &scope,
    )
    .unwrap()
    .expect("cached");
    let stagecoach_mcp::output::Resolution::Output(page) = resolution else {
        panic!("note recovery must deliver output")
    };
    let mut text = match &page.view {
        stagecoach_mcp::output::View::Fragment { value } => value.clone(),
        other => panic!("note recovery is text: {other:?}"),
    };
    let mut after = page.page.next.clone();
    let mut steps = 0;
    while let Some(n) = after {
        // The note's continuation chains the stopped-set call after its last fragment;
        // that call is not a continuation (no `_page`) and ends the walk here.
        if n.args.get("_page").is_none() {
            assert_eq!(n.tool, "changes");
            break;
        }
        let r = stagecoach_mcp::output::resolve("changes", &n.args, &scope)
            .unwrap()
            .expect("cached");
        let stagecoach_mcp::output::Resolution::Output(p) = r else {
            panic!()
        };
        if let stagecoach_mcp::output::View::Fragment { value } = &p.view {
            text.push_str(value);
        }
        after = p.page.next.clone();
        steps += 1;
        assert!(steps < 20, "the note continuation never terminated");
    }
    assert_eq!(
        text, whole_note,
        "the continuation re-delivers the note whole"
    );
    // And the model-facing content names the stopped set as a usable call.
    let said = out.content("act");
    assert!(
        said.contains(&format!("changes({})", json!({"set_id": x.set_id}))),
        "{said}"
    );
}

#[test]
fn refused_keys_leave_room_for_later_writes_in_the_run() {
    // Mail 25 already sits in Archive: a duplicate destination is refused, where flagged
    // mail (an explicit request by key) now moves.
    let mut duplicate = message(25);
    duplicate.envelope.at.folder = "Archive".into();
    duplicate.envelope.at.id = "dup-25".into();
    let mail = Arc::new(FakeMail::new((0..=25).map(message).chain([duplicate])));
    let core = Arc::new(Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let keys: Vec<_> = (0..25).map(|n| format!("{n}@fixture")).collect();
    let script = format!(
        "await mail.act({{action:'archive',folder:'Inbox',keys:['25@fixture']}});
         await mail.act({{action:'archive',folder:'Inbox',keys:{}}});
         return null;",
        json!(keys)
    );
    let set = ctx();
    let result = run::execute(core.clone(), &script, &set, false);
    assert!(result.incomplete);
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(mail.list("Archive", usize::MAX).unwrap().len(), 26);
    let undo = core
        .act(ActInput::Undo { set_id: set.set_id }, &ctx())
        .unwrap();
    assert_eq!(undo["incomplete"], false, "{undo}");
    assert_eq!(mail.list("Inbox", usize::MAX).unwrap().len(), 26);
}

#[test]
fn a_move_reconciled_after_a_lost_reply_allows_later_writes_and_full_undo() {
    let mail = Arc::new(FakeMail::new((0..=21).map(message)));
    mail.script(MoveFault::ServiceAfter);
    let core = Arc::new(Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let keys: Vec<_> = (1..=21).map(|n| format!("{n}@fixture")).collect();
    let set = ctx();
    let run = run::execute(
        core.clone(),
        &format!(
            "await mail.act({{action:'archive',folder:'Inbox',keys:['0@fixture']}});
         await mail.act({{action:'archive',folder:'Inbox',keys:{}}}); return null;",
            json!(keys)
        ),
        &set,
        false,
    );
    assert!(run.error.is_none(), "{:?}", run.error);
    assert_eq!(mail.list("Archive", usize::MAX).unwrap().len(), 22);
    let undo = core
        .act(ActInput::Undo { set_id: set.set_id }, &ctx())
        .unwrap();
    assert_eq!(undo["incomplete"], false, "{undo}");
    assert!(mail.list("Archive", usize::MAX).unwrap().is_empty());
}

#[test]
fn ambiguous_move_reconciled_by_capacity_refuses_the_next_write() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let store = SqliteStore::open(&db).unwrap();
    let set = ctx();
    let id = store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &MailKey("missing@fixture".into()),
                from: "Inbox",
                to: "Archive",
                via: "mcp",
                at: 1,
                set_id: Some(&set.set_id),
                label: None,
            },
            None,
        )
        .unwrap();
    let mail = Arc::new(FakeMail::new([message(1)]));
    let core = Arc::new(Core::new(Mail(mail.clone()), store, vec![]));
    let run = run::execute(
        core,
        "await mail.act({action:'archive',folder:'Inbox',keys:['1@fixture']});",
        &set,
        false,
    );
    let error = run.error.expect("the next write must be refused");
    assert!(
        error.message.contains("inspect status and open intents"),
        "{error:?}"
    );
    assert!(mail.list("Archive", usize::MAX).unwrap().is_empty());
    assert_eq!(mail.list("Inbox", usize::MAX).unwrap().len(), 1);
    let store = SqliteStore::open(db).unwrap();
    assert_eq!(
        store.get_move(id).unwrap().unwrap().state,
        MoveState::Unverified
    );
    assert_eq!(
        store
            .changes(Some(&set.set_id), &set.subject)
            .unwrap()
            .len(),
        1
    );
    // ambiguous move halts the run after a caught refusal.
    {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let store = SqliteStore::open(&db).unwrap();
        let set = ctx();
        let id = store
            .begin_move(
                stagecoach_types::MoveIntent {
                    key: &MailKey("missing@fixture".into()),
                    from: "Inbox",
                    to: "Archive",
                    via: "mcp",
                    at: 1,
                    set_id: Some(&set.set_id),
                    label: None,
                },
                None,
            )
            .unwrap();
        let mail = Arc::new(FakeMail::new([message(1)]));
        let core = Arc::new(Core::new(Mail(mail.clone()), store, vec![]));
        let run = run::execute(
            core,
            "try { await mail.act({action:'archive',folder:'Inbox',keys:['1@fixture']}); } catch (e) {} await mail.act({action:'archive',folder:'Inbox',keys:['1@fixture']});",
            &set,
            false,
        );
        run.error.expect("the retried write must be refused");
        assert!(mail.list("Archive", usize::MAX).unwrap().is_empty());
        assert_eq!(mail.list("Inbox", usize::MAX).unwrap().len(), 1);
        let store = SqliteStore::open(db).unwrap();
        assert_eq!(
            store.get_move(id).unwrap().unwrap().state,
            MoveState::Unverified
        );
        assert_eq!(
            store
                .changes(Some(&set.set_id), &set.subject)
                .unwrap()
                .len(),
            1
        );
    }
}

#[test]
fn act_undo_changes_and_pending_send_wire_bytes() {
    let c = Core::new(
        FakeMail::new([message(1)]),
        SqliteStore::in_memory().unwrap(),
        vec![],
    );
    let mut x = ctx();
    x.set_id = "original".into();
    let act = c
        .act(
            ActInput::Archive {
                keys: vec![message(1).envelope.key.0],
                folder: "Inbox".into(),
            },
            &x,
        )
        .unwrap();
    let changes = c
        .changes(
            ChangesInput {
                set_id: Some(x.set_id.clone()),
                pending_id: None,
            },
            &x,
        )
        .unwrap();
    x.set_id = "reverse".into();
    let undo = c
        .act(
            ActInput::Undo {
                set_id: "original".into(),
            },
            &x,
        )
        .unwrap();
    let mut send = c.send(draft(), &x).unwrap();
    let id = send["pending_id"].as_str().unwrap();
    assert_eq!(id.len(), 64);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(send["expires_at"].as_i64().unwrap() > 0);
    let mut review = c
        .changes(
            ChangesInput {
                set_id: Some(x.set_id.clone()),
                pending_id: Some(id.into()),
            },
            &x,
        )
        .unwrap();
    send["pending_id"] = json!("generated");
    send["expires_at"] = json!(0);
    review["items"][0]["pending_id"] = json!("generated");
    review["items"][0]["expires_at"] = json!(0);
    let mut expected = include_str!("fixtures/write-receipts.jsonl").lines();
    assert_eq!(Some(send.to_string().as_str()), expected.next());
    for (tool, mut receipt) in [
        ("act", act),
        ("act", undo),
        ("changes", changes),
        ("changes", review),
    ] {
        for row in receipt["changes"].as_array_mut().into_iter().flatten() {
            assert!(row["at"].is_i64());
            row["at"] = json!(0);
        }
        let mut view = support::render(tool, &json!({}), receipt.clone()).unwrap();
        view.seq = 0;
        assert_eq!(Some(receipt.to_string().as_str()), expected.next());
        assert_eq!(
            Some(serde_json::to_value(view).unwrap().to_string().as_str()),
            expected.next()
        );
    }
    assert!(expected.next().is_none());
}

#[test]
fn a_run_can_reverse_multiple_large_sets() {
    let mail = Arc::new(FakeMail::new((0..44).map(message)));
    let core = Arc::new(Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let mut script = String::new();
    for batch in 0..2 {
        let set = ctx();
        let keys = (batch * 22..(batch + 1) * 22)
            .map(|i| message(i).envelope.key.0)
            .collect();
        core.act(
            ActInput::Archive {
                keys,
                folder: INBOX.into(),
            },
            &set,
        )
        .unwrap();
        script.push_str(&format!(
            "await mail.act({{action:'undo',set_id:{}}});",
            json!(set.set_id)
        ));
    }
    script.push_str("return null;");
    assert_eq!(mail.list(ARCHIVE, usize::MAX).unwrap().len(), 44);
    let run = run::execute(core, &script, &ctx(), false);
    assert!(run.error.is_none(), "{:?}", run.error);
    assert!(mail.list(ARCHIVE, usize::MAX).unwrap().is_empty());
    assert_eq!(mail.list(INBOX, usize::MAX).unwrap().len(), 44);
}

#[test]
fn an_undo_of_another_sets_outbox_does_not_cap_later_drafts() {
    let mail = Arc::new(FakeMail::default());
    let core = Arc::new(Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let source = ctx();
    core.send(draft(), &source).unwrap();
    core.draft(draft(), &source).unwrap();
    let script = format!(
        "await mail.act({{action:'undo',set_id:{}}});
         for (let i=0; i<22; i++) await mail.draft({});
         return null;",
        json!(source.set_id),
        draft(),
    );
    let run = run::execute(core, &script, &ctx(), false);
    assert!(run.error.is_none(), "{:?}", run.error);
    assert_eq!(mail.list("Drafts", 100).unwrap().len(), 22);
    assert_eq!(mail.list("Trash", 100).unwrap().len(), 1);
}

#[test]
fn read_only_run_and_status_report_pending_confirmations_via_targeted_queries() {
    let store = SqliteStore::in_memory().unwrap();
    let core = Arc::new(Core::new(FakeMail::default(), store, vec![]));
    let owner = ctx();
    let mut expected_ids = Vec::new();
    for _ in 0..7 {
        let send = core.send(draft(), &owner).unwrap();
        expected_ids.push(send["pending_id"].as_str().unwrap().to_owned());
    }
    // A second set is closed via undo and must not appear in status or pending_in_set.
    let closed_ctx = ctx();
    core.send(draft(), &closed_ctx).unwrap();
    core.act(
        ActInput::Undo {
            set_id: closed_ctx.set_id.clone(),
        },
        &closed_ctx,
    )
    .unwrap();

    // Status keeps total count of all open pending confirmations and truncates preview to 5 oldest-first.
    let status = core.status(StatusInput::default(), &owner).unwrap();
    assert_eq!(status.decisions["pending_confirmations"], 7);
    assert_eq!(status.pending.len(), 5);
    assert_eq!(
        status
            .pending
            .iter()
            .map(|p| p.pending_id.as_str())
            .collect::<Vec<_>>(),
        expected_ids
            .iter()
            .take(5)
            .map(String::as_str)
            .collect::<Vec<_>>()
    );

    // Read-only run with the same set_id still reports pending_in_set oldest-first.
    let ro = run::execute(core.clone(), "return 1;", &owner, true);
    assert!(ro.error.is_none());
    assert_eq!(
        ro.pending
            .iter()
            .map(|p| p.pending_id.as_str())
            .collect::<Vec<_>>(),
        expected_ids.iter().map(String::as_str).collect::<Vec<_>>()
    );

    // Closed set reports no pending items on read-only run.
    let ro_closed = run::execute(core, "return 1;", &closed_ctx, true);
    assert!(ro_closed.error.is_none());
    assert!(ro_closed.pending.is_empty());
}

/// Every open matter question is a decision `status` counts exactly; the first ones come with
/// what they ask, the answers they take and the mail they are about, so the card answers in place.
#[test]
fn status_counts_every_open_question_and_lists_the_first_ones_to_answer() {
    let store = SqliteStore::in_memory().unwrap();
    // The store rebuilds a matter's title from its cached to-do: each record carries one.
    let record = |uid: &str, title: &str, state: &str, question: Option<serde_json::Value>| {
        let mut r: matter::Record = serde_json::from_value(json!({
            "matter": {"uid": uid, "title": title, "kind": "user_action", "state": state, "keys": [], "mails": []},
            "calendar": "Tasks", "mem_pointer": null,
            "cache": {"todo": null, "mails": [], "outcomes": []},
            "question": question
        }))
        .unwrap();
        let mut cached = todo(uid, None, None);
        cached.title = title.into();
        r.cache.todo = Some(cached);
        store.save_matter(&r).unwrap();
    };
    let ask = |id: &str| json!({"kind":"turn_change","id":id,"text":"You replied: is this step done?","answers":["wait","keep_open"]});
    // Twelve open questions titled backwards: the card lists them by title, and only the first ten.
    for i in 0..12 {
        record(
            &format!("matter-{i}"),
            &format!("{:02} Invoice", 99 - i),
            "open",
            Some(ask(&format!("q{i}"))),
        );
    }
    // A closed matter's question and an open matter without one are not decisions.
    record("closed", "00 Done", "done", Some(ask("q-done")));
    record("quiet", "01 No question", "open", None);
    // One with its next step and the mail it is about.
    let mut mailed: matter::Record = serde_json::from_value(json!({
        "matter": {"uid": "mailed", "title": "02 With mail", "kind": "user_action", "state": "open", "keys": [], "mails": []},
        "calendar": "Tasks", "mem_pointer": null,
        "cache": {"todo": null, "mails": [{"key":"7@fixture","folder":"Inbox","sender":"billing@example.test","subject":"Invoice for November"}], "outcomes": []},
        "question": ask("q-mail")
    }))
    .unwrap();
    let mut next = todo("pay", None, None);
    next.title = "02 With mail".into();
    next.description = Some("Check the amount before paying.".into());
    mailed.cache.todo = Some(next);
    store.save_matter(&mailed).unwrap();
    // A matter without a to-do is named by the mail it is about.
    let by_mail: matter::Record = serde_json::from_value(json!({
        "matter": {"uid": "by-mail", "title": "", "kind": "user_action", "state": "open", "keys": [], "mails": []},
        "calendar": "Tasks", "mem_pointer": null,
        "cache": {"todo": null, "mails": [{"key":"8@fixture","folder":null,"sender":"someone@example.test","subject":"01 Named by its mail"}], "outcomes": []},
        "question": ask("q-by-mail")
    }))
    .unwrap();
    store.save_matter(&by_mail).unwrap();
    let c = Core::new(FakeMail::default(), store, vec![]);
    let status = c.status(StatusInput::default(), &ctx()).unwrap();
    assert_eq!(status.decisions["open_questions"], 14);
    assert_eq!(status.needs_you, 14);
    assert_eq!(
        status
            .open_questions
            .iter()
            .map(|q| q.title.as_str())
            .collect::<Vec<_>>(),
        [
            "01 Named by its mail",
            "02 With mail",
            "88 Invoice",
            "89 Invoice",
            "90 Invoice",
            "91 Invoice",
            "92 Invoice",
            "93 Invoice",
            "94 Invoice",
            "95 Invoice"
        ]
    );
    let named = &status.open_questions[0];
    assert_eq!(named.uid, "by-mail");
    assert_eq!(named.next_step, None);
    assert_eq!(
        named.mail.as_ref().map(|m| m.folder.clone()),
        Some(None),
        "a mail whose location is unknown keeps its absent folder"
    );
    let first = &status.open_questions[1];
    assert_eq!(first.uid, "mailed");
    assert_eq!(
        first.next_step.as_deref(),
        Some("Check the amount before paying.")
    );
    assert_eq!(first.question.id, "q-mail");
    assert_eq!(
        first.mail,
        Some(matter::MailRef {
            key: "7@fixture".into(),
            folder: Some("Inbox".into()),
            sender: "billing@example.test".into(),
            subject: "Invoice for November".into(),
        })
    );
    assert_eq!(status.open_questions[2].uid, "matter-11");
    // The card sees the same entities beside the exact count.
    let v = status_page(&c);
    assert_eq!(v["decisions"]["open_questions"], 14);
    assert_eq!(v["open_questions"].as_array().unwrap().len(), 10);
    assert_eq!(v["open_questions"][0]["title"], "01 Named by its mail");
    assert_eq!(v["open_questions"][0]["question"]["id"], "q-by-mail");
    assert_eq!(
        v["open_questions"][0]["mail"],
        json!({"key":"8@fixture","sender":"someone@example.test","subject":"01 Named by its mail"})
    );
    assert_eq!(v["open_questions"][1]["title"], "02 With mail");
    assert_eq!(
        v["open_questions"][1]["next_step"],
        "Check the amount before paying."
    );
    assert_eq!(v["open_questions"][1]["question"]["id"], "q-mail");
    assert_eq!(
        v["open_questions"][1]["question"]["answers"],
        json!(["wait", "keep_open"])
    );
    assert_eq!(
        v["open_questions"][1]["mail"],
        json!({"key":"7@fixture","folder":"Inbox","sender":"billing@example.test","subject":"Invoice for November"})
    );
    assert!(v["open_questions"][2].get("mail").is_none());
    assert!(v["open_questions"][2].get("next_step").is_none());
    let text = support::render("status", &json!({}), status)
        .unwrap()
        .content("status");
    assert!(text.contains("14 need you"), "{text}");
}

#[test]
fn recent_sets_summary_path_matches_fallback_across_label_edge_cases() {
    use stagecoach_types::calendar::*;

    use stagecoach_types::anyhow_free::Result as StoreResult;
    struct FallbackRecentStore(SqliteStore);
    impl Store for FallbackRecentStore {
        fn changes(&self, set_id: Option<&str>, subject: &str) -> StoreResult<Vec<ChangeRecord>> {
            self.0.changes(set_id, subject)
        }
        fn set_is_closed(&self, set: &str) -> StoreResult<bool> {
            self.0.set_is_closed(set)
        }
        fn matter_deliveries(&self) -> StoreResult<Vec<matter::Delivery>> {
            unimplemented!()
        }
        fn claim_matter_delivery(&self, _: &str, _: &str) -> StoreResult<bool> {
            unimplemented!()
        }
        fn finish_matter_delivery(
            &self,
            _: &matter::Delivery,
            _: &str,
            _: &str,
        ) -> StoreResult<()> {
            unimplemented!()
        }
        fn publish_judgment(&self, _: &Verdict, _: Option<&Message>) -> StoreResult<()> {
            unimplemented!()
        }
        fn matter_mail_location(&self, _: &MailKey) -> StoreResult<Option<MoveRecord>> {
            unimplemented!()
        }
        fn matter_inputs(&self) -> StoreResult<Vec<MatterInput>> {
            unimplemented!()
        }
        fn sent_header(&self, _: &MailKey) -> StoreResult<Option<Message>> {
            unimplemented!()
        }
        fn cache_sent_header(&self, _: &Message) -> StoreResult<()> {
            unimplemented!()
        }
        fn has_sent_receipt(&self, _: &str, _: &MailKey) -> StoreResult<bool> {
            unimplemented!()
        }
        fn finish_matter_mail(&self, _: &MailKey) -> StoreResult<()> {
            unimplemented!()
        }
        fn commit_matter_changes(
            &self,
            _: &str,
            _: Option<&matter::Record>,
            _: &CalendarChange,
            _: &[i64],
        ) -> StoreResult<CalendarChange> {
            unimplemented!()
        }
        fn matters(&self) -> StoreResult<Vec<matter::Record>> {
            unimplemented!()
        }
        fn matter_census(&self) -> StoreResult<matter::MatterCensus> {
            unimplemented!()
        }
        fn publish_matter_census(
            &self,
            _: &[matter::Record],
            _: &std::collections::BTreeSet<String>,
        ) -> StoreResult<()> {
            unimplemented!()
        }
        fn close_set(&self, _: &str, _: &str, _: i64) -> StoreResult<()> {
            unimplemented!()
        }
        fn insert_outbox(&self, _: &OutboxRecord) -> StoreResult<()> {
            unimplemented!()
        }
        fn replace_pending_mail(
            &self,
            _: &str,
            _: &[u8],
            _: i64,
            _: &OutboxRecord,
        ) -> StoreResult<()> {
            unimplemented!()
        }
        fn outbox(&self, _: &str) -> StoreResult<Option<OutboxRecord>> {
            unimplemented!()
        }
        fn list_outbox(&self, _: Option<&str>, _: &str) -> StoreResult<Vec<OutboxRecord>> {
            unimplemented!()
        }
        fn claim_outbox(
            &self,
            _: &str,
            _: &str,
            _: &[u8],
            _: i64,
            _: OutboxState,
        ) -> StoreResult<bool> {
            unimplemented!()
        }
        fn finish_outbox(
            &self,
            _: &str,
            _: OutboxState,
            _: OutboxState,
            _: Option<&str>,
            _: Option<&str>,
        ) -> StoreResult<()> {
            unimplemented!()
        }
        fn begin_calendar(&self, _: &CalendarChange) -> StoreResult<i64> {
            unimplemented!()
        }
        fn finish_calendar(&self, _: &CalendarChange) -> StoreResult<()> {
            unimplemented!()
        }
        fn confirm_matter_step(&self, _: &CalendarChange) -> StoreResult<()> {
            unimplemented!()
        }
        fn calendar_change(&self, _: i64) -> StoreResult<Option<CalendarChange>> {
            unimplemented!()
        }
        fn calendar_changes(&self) -> StoreResult<Vec<CalendarChange>> {
            unimplemented!()
        }
        fn get_setting(&self, _: &str) -> StoreResult<Option<String>> {
            unimplemented!()
        }
        fn put_setting(&self, _: &str, _: &str) -> StoreResult<()> {
            unimplemented!()
        }
        fn verdict(&self, _: &MailKey) -> StoreResult<Option<Verdict>> {
            unimplemented!()
        }
        fn put_verdict(&self, _: &Verdict) -> StoreResult<()> {
            unimplemented!()
        }
        fn unjudgeable(&self) -> StoreResult<Vec<Verdict>> {
            unimplemented!()
        }
        fn begin_move(&self, _: MoveIntent<'_>, _: Option<i64>) -> StoreResult<i64> {
            unimplemented!()
        }
        fn finish_move(&self, _: i64, _: MoveState) -> StoreResult<()> {
            unimplemented!()
        }
        fn record_rejected(&self, _: MoveIntent<'_>) -> StoreResult<i64> {
            unimplemented!()
        }
        fn open_intents(&self) -> StoreResult<Vec<MoveRecord>> {
            unimplemented!()
        }
        fn get_move(&self, _: i64) -> StoreResult<Option<MoveRecord>> {
            unimplemented!()
        }
        fn last_move(&self, _: &MailKey) -> StoreResult<Option<MoveRecord>> {
            unimplemented!()
        }
        fn recent_moves(&self, _: usize) -> StoreResult<Vec<MoveRecord>> {
            unimplemented!()
        }
        fn set_hands_off(&self, _: &MailKey, _: i64) -> StoreResult<()> {
            unimplemented!()
        }
        fn is_hands_off(&self, _: &MailKey) -> StoreResult<bool> {
            unimplemented!()
        }
        fn recent_corrections(&self, _: usize) -> StoreResult<Vec<Correction>> {
            unimplemented!()
        }
        fn mem_lock(&self) -> StoreResult<Box<dyn Send>> {
            unimplemented!()
        }
        fn lock(&self) -> StoreResult<Box<dyn Send>> {
            unimplemented!()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("recent-parity.sqlite");
    let store = SqliteStore::open(&db_path).unwrap();
    let now = chrono::Utc::now().timestamp();

    // 1. Rejected move set
    store
        .record_rejected(MoveIntent {
            key: &MailKey("rej@example.test".into()),
            from: INBOX,
            to: ARCHIVE,
            via: "mcp",
            at: now - 50,
            set_id: Some("set-rejected-move"),
            label: Some("Invoice — Billing"),
        })
        .unwrap();

    // 2. Executed move + outbox in same set (move wins)
    let mv_id = store
        .begin_move(
            MoveIntent {
                key: &MailKey("ok@example.test".into()),
                from: INBOX,
                to: ARCHIVE,
                via: "mcp",
                at: now - 40,
                set_id: Some("set-move-wins"),
                label: Some("Newsletter — News"),
            },
            None,
        )
        .unwrap();
    store.finish_move(mv_id, MoveState::Executed).unwrap();
    store
        .insert_outbox(&OutboxRecord {
            id: "o-shadowed".into(),
            set_id: "set-move-wins".into(),
            subject: "owner".into(),
            kind: OutboxKind::Draft,
            state: OutboxState::Saved,
            payload: r#"{"to":"a@b","subject":"Shadowed","body":"x"}"#.into(),
            backend_id: None,
            token_hash: None,
            expires: 0,
            result: None,
            at: now - 39,
        })
        .unwrap();

    // 3. Expired pending send
    store
        .insert_outbox(&OutboxRecord {
            id: "o-expired".into(),
            set_id: "set-expired-send".into(),
            subject: "owner".into(),
            kind: OutboxKind::Send,
            state: OutboxState::Pending,
            payload: r#"{"action":{"to":"a@b","subject":"Expired","body":"x","reply_key":null,"reply_folder":null},"token":"t"}"#.into(),
            backend_id: None,
            token_hash: None,
            expires: now - 10,
            result: None,
            at: now - 30,
        })
        .unwrap();

    // 4. Closed-set pending send
    store
        .insert_outbox(&OutboxRecord {
            id: "o-closed".into(),
            set_id: "set-closed-send".into(),
            subject: "owner".into(),
            kind: OutboxKind::Send,
            state: OutboxState::Pending,
            payload: r#"{"action":{"to":"a@b","subject":"Closed","body":"x","reply_key":null,"reply_folder":null},"token":"t"}"#.into(),
            backend_id: None,
            token_hash: None,
            expires: now + 600,
            result: None,
            at: now - 20,
        })
        .unwrap();
    store
        .close_set("set-closed-send", "owner", now - 19)
        .unwrap();

    // 5. Open pending send
    store
        .insert_outbox(&OutboxRecord {
            id: "o-open".into(),
            set_id: "set-open-send".into(),
            subject: "owner".into(),
            kind: OutboxKind::Send,
            state: OutboxState::Pending,
            payload: r#"{"action":{"to":"a@b","subject":"Open","body":"x","reply_key":null,"reply_folder":null},"token":"t"}"#.into(),
            backend_id: None,
            token_hash: None,
            expires: now + 600,
            result: None,
            at: now - 10,
        })
        .unwrap();

    // 6. Claimed matter calendar edit folded into matter step
    let todo_ev = Event {
        id: "ev-1".into(),
        uid: "u-1".into(),
        recurrence_id: None,
        recurring: false,
        component: Component::Todo,
        timezone: Some("UTC".into()),
        organizer: None,
        sequence: 0,
        status: None,
        transparency: None,
        calendar: "Tasks".into(),
        title: "Follow up".into(),
        start: None,
        end: None,
        due: None,
        completed: None,
        priority: None,
        location: None,
        description: None,
        attendees: vec![],
        recurrence: None,
        revision: Some("r1".into()),
        source: None,
        busy: false,
    };
    let mut matter_step = CalendarChange {
        matter_edit: true,
        matter_origin: None,
        transfer_matter: None,
        restore_origin: None,
        at: Some(now - 5),
        set_id: Some("set-claimed-matter".into()),
        id: 0,
        calendar: "Tasks".into(),
        operation: "create".into(),
        before: None,
        proposed: Some(CalendarSnapshot {
            event: todo_ev.clone(),
            source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
        }),
        mutation: None,
        undo: None,
        reverses: None,
        undone_by: None,
        rejected: false,
    };
    let step_id = store.begin_calendar(&matter_step).unwrap();
    matter_step.id = step_id;
    matter_step.mutation = Some(CalendarMutation::Applied {
        object_id: "ev-1".into(),
        event: Some(todo_ev.clone()),
    });
    store.finish_calendar(&matter_step).unwrap();

    let mut matter_parent = CalendarChange {
        matter_edit: false,
        matter_origin: None,
        transfer_matter: None,
        restore_origin: None,
        at: Some(now - 4),
        set_id: Some("set-claimed-matter".into()),
        id: 0,
        calendar: "Tasks".into(),
        operation: "matter".into(),
        before: None,
        proposed: Some(CalendarSnapshot {
            event: todo_ev.clone(),
            source: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
        }),
        mutation: None,
        undo: None,
        reverses: None,
        undone_by: None,
        rejected: false,
    };
    let parent_id = store.begin_calendar(&matter_parent).unwrap();
    matter_parent.id = parent_id;
    matter_parent.mutation = Some(CalendarMutation::Applied {
        object_id: "ev-1".into(),
        event: Some(todo_ev),
    });
    matter_parent.undo = Some(CalendarUndo::Matter {
        uid: "u-1".into(),
        version: "1".into(),
        steps: vec![step_id],
        previous: None,
    });
    store.finish_calendar(&matter_parent).unwrap();

    let direct_core = Core::new(FakeMail::default(), store, vec![]);
    let fallback_core = Core::new(
        FakeMail::default(),
        FallbackRecentStore(SqliteStore::open(&db_path).unwrap()),
        vec![],
    );
    let owner = Ctx::new("owner");
    let direct_out = direct_core
        .changes(ChangesInput::default(), &owner)
        .unwrap();
    let fallback_out = fallback_core
        .changes(ChangesInput::default(), &owner)
        .unwrap();
    assert_eq!(direct_out, fallback_out);

    let sets = direct_out["sets"].as_array().unwrap();
    let label_of = |id: &str| {
        sets.iter().find(|s| s["set_id"] == id).unwrap()["label"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(label_of("set-rejected-move"), "Invoice not moved");
    assert_eq!(label_of("set-move-wins"), "Newsletter archived");
    assert_eq!(
        label_of("set-expired-send"),
        "Reply “Expired” waiting expired"
    );
    assert_eq!(
        label_of("set-closed-send"),
        "Reply “Closed” closed for confirmation"
    );
    assert_eq!(
        label_of("set-open-send"),
        "Reply “Open” waiting for confirmation"
    );
    assert_eq!(label_of("set-claimed-matter"), "Follow up changed");
    assert_eq!(direct_out["pending"].as_array().unwrap().len(), 1);
    assert_eq!(direct_out["pending"][0]["pending_id"], "o-open");
}

#[test]
fn mcp_move_batch_uses_constant_folder_scans_zero_reads_and_one_batch_move() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Counts {
        list: AtomicUsize,
        find: AtomicUsize,
        find_envelope: AtomicUsize,
        read: AtomicUsize,
        move_mails: AtomicUsize,
    }
    impl Counts {
        fn reset(&self) {
            self.list.store(0, Ordering::SeqCst);
            self.find.store(0, Ordering::SeqCst);
            self.find_envelope.store(0, Ordering::SeqCst);
            self.read.store(0, Ordering::SeqCst);
            self.move_mails.store(0, Ordering::SeqCst);
        }
        fn snapshot(&self) -> (usize, usize, usize, usize, usize) {
            (
                self.list.load(Ordering::SeqCst),
                self.find.load(Ordering::SeqCst),
                self.find_envelope.load(Ordering::SeqCst),
                self.read.load(Ordering::SeqCst),
                self.move_mails.load(Ordering::SeqCst),
            )
        }
    }
    struct CountingMail {
        inner: Arc<FakeMail>,
        counts: Arc<Counts>,
    }
    impl MailBackend for CountingMail {
        fn list(&self, folder: &str, limit: usize) -> Result<Vec<Envelope>, BackendError> {
            self.counts.list.fetch_add(1, Ordering::SeqCst);
            self.inner.list(folder, limit)
        }
        fn read(&self, at: &Location) -> Result<Message, BackendError> {
            self.counts.read.fetch_add(1, Ordering::SeqCst);
            self.inner.read(at)
        }
        fn find(&self, folder: &str, key: &MailKey) -> Result<Option<Location>, BackendError> {
            self.counts.find.fetch_add(1, Ordering::SeqCst);
            self.inner.find(folder, key)
        }
        fn find_envelope(
            &self,
            folder: &str,
            key: &MailKey,
        ) -> Result<Option<Envelope>, BackendError> {
            self.counts.find_envelope.fetch_add(1, Ordering::SeqCst);
            self.inner.find_envelope(folder, key)
        }
        fn move_mails(&self, from: &str, ids: &[String], to: &str) -> Result<(), BackendError> {
            self.counts.move_mails.fetch_add(1, Ordering::SeqCst);
            self.inner.move_mails(from, ids, to)
        }
        fn move_mail(&self, at: &Location, to: &str) -> Result<(), BackendError> {
            self.inner.move_mail(at, to)
        }
        fn folders(&self) -> Result<Vec<String>, BackendError> {
            self.inner.folders()
        }
        fn search(
            &self,
            folder: &str,
            query: &str,
            limit: usize,
        ) -> Result<Vec<Envelope>, BackendError> {
            self.inner.search(folder, query, limit)
        }
        fn send(&self, mail: &MailComposition) -> Result<(), BackendError> {
            self.inner.send(mail)
        }
        fn save_draft(&self, mail: &MailComposition) -> Result<SavedDraft, BackendError> {
            self.inner.save_draft(mail)
        }
        fn delete_draft(&self, draft: &SavedDraft) -> Result<(), BackendError> {
            self.inner.delete_draft(draft)
        }
    }

    // 1. N=25 authorized moves via Archive, Move, and Trash: 4 scans, 0 finds, 0 reads, 1 move_mails.
    {
        let inner = Arc::new(FakeMail::new((0..25).map(message)));
        let counts = Arc::new(Counts::default());
        let core = Core::new(
            CountingMail {
                inner: inner.clone(),
                counts: counts.clone(),
            },
            SqliteStore::in_memory().unwrap(),
            vec!["Projects".into()],
        );
        let keys: Vec<String> = (0..25).map(|i| format!("{i}@fixture")).collect();

        counts.reset();
        let archived = core
            .act(
                ActInput::Archive {
                    keys: keys.clone(),
                    folder: "Inbox".into(),
                },
                &ctx(),
            )
            .unwrap();
        assert_eq!(archived["incomplete"], false);
        assert_eq!(counts.snapshot(), (4, 0, 0, 0, 1));

        counts.reset();
        let moved = core
            .act(
                ActInput::Move {
                    keys: keys.clone(),
                    folder: "Archive".into(),
                    to: "Projects".into(),
                },
                &ctx(),
            )
            .unwrap();
        assert_eq!(moved["incomplete"], false);
        assert_eq!(counts.snapshot(), (4, 0, 0, 0, 1));

        counts.reset();
        let trashed = core
            .act(
                ActInput::Trash {
                    keys,
                    folder: "Projects".into(),
                },
                &ctx(),
            )
            .unwrap();
        assert_eq!(trashed["incomplete"], false);
        assert_eq!(counts.snapshot(), (4, 0, 0, 0, 1));
    }

    // 2. Mixed batch of 25 keys (21 valid, 1 flagged, 1 destination duplicate, 1 already in Archive, 1 missing):
    //    4 scans, 0 finds, 0 reads, 1 move_mails; exact outcomes, reasons, and labels. The
    //    flagged mail is an explicit request by key, so it moves like the others.
    {
        let mut msgs: Vec<Message> = (0..21).map(message).collect();
        let mut flagged = message(21);
        flagged.envelope.flagged = true;
        flagged.envelope.subject = "Flagged Item".into();
        msgs.push(flagged);

        let mut dup_src = message(22);
        dup_src.envelope.subject = "Duplicate Item".into();
        let mut dup_dst = dup_src.clone();
        dup_dst.envelope.at.folder = "Archive".into();
        dup_dst.envelope.at.id = "dup-dst".into();
        msgs.push(dup_src);
        msgs.push(dup_dst);

        let mut already_moved = message(23);
        already_moved.envelope.at.folder = "Archive".into();
        msgs.push(already_moved);

        let inner = Arc::new(FakeMail::new(msgs));
        let counts = Arc::new(Counts::default());
        let core = Core::new(
            CountingMail {
                inner: inner.clone(),
                counts: counts.clone(),
            },
            SqliteStore::in_memory().unwrap(),
            vec![],
        );
        let mut keys: Vec<String> = (0..24).map(|i| format!("{i}@fixture")).collect();
        keys.push("24@fixture".into()); // missing from both folders

        let set = ctx();
        counts.reset();
        let receipt = core
            .act(
                ActInput::Archive {
                    keys,
                    folder: "Inbox".into(),
                },
                &set,
            )
            .unwrap();
        assert_eq!(receipt["incomplete"], true);
        assert_eq!(counts.snapshot(), (4, 0, 0, 0, 1));

        let changes = receipt["changes"].as_array().unwrap();
        assert_eq!(changes.len(), 25);
        let row = |k: &str| changes.iter().find(|c| c["key"] == k).unwrap();
        assert_eq!(row("0@fixture")["state"], "executed");
        assert_eq!(row("0@fixture")["outcome"], "done");
        assert_eq!(
            row("0@fixture")["label"],
            "Subject — Sender <sender@example.test>"
        );
        assert_eq!(row("21@fixture")["state"], "executed");
        assert_eq!(row("21@fixture")["outcome"], "done");
        assert_eq!(row("21@fixture")["reason"], json!(null));
        assert_eq!(
            row("21@fixture")["label"],
            "Flagged Item — Sender <sender@example.test>"
        );
        assert_eq!(row("22@fixture")["state"], "rejected");
        assert_eq!(row("22@fixture")["outcome"], "refused");
        assert_eq!(
            row("22@fixture")["reason"],
            "mail key already exists in destination; resolve the duplicate first"
        );
        assert_eq!(
            row("22@fixture")["label"],
            "Duplicate Item — Sender <sender@example.test>"
        );
        assert_eq!(row("23@fixture")["state"], "rejected");
        assert_eq!(row("23@fixture")["outcome"], "done");
        assert_eq!(
            row("23@fixture")["reason"],
            "mail is absent from the planned source; refresh the plan"
        );
        assert_eq!(row("24@fixture")["state"], "rejected");
        assert_eq!(row("24@fixture")["outcome"], "skipped");
        assert_eq!(
            row("24@fixture")["reason"],
            "mail is absent from the planned source; refresh the plan"
        );

        // Standalone changes({set_id}) classifies all 4 rejected rows with <=1 scan per folder and 0 finds.
        counts.reset();
        let inspected = core
            .changes(
                ChangesInput {
                    set_id: Some(set.set_id),
                    pending_id: None,
                },
                &ctx(),
            )
            .unwrap();
        let (lists, finds, find_envelopes, reads, moves) = counts.snapshot();
        assert!(lists <= 2, "expected <= 2 folder scans, got {lists}");
        assert_eq!((finds, find_envelopes, reads, moves), (0, 0, 0, 0));
        let inspected_changes = inspected["changes"].as_array().unwrap();
        let irow = |k: &str| inspected_changes.iter().find(|c| c["key"] == k).unwrap();
        assert_eq!(irow("21@fixture")["outcome"], "done");
        assert_eq!(irow("22@fixture")["outcome"], "refused");
        assert_eq!(irow("23@fixture")["outcome"], "done");
        assert_eq!(irow("24@fixture")["outcome"], "skipped");
    }

    // 3. One flagged mail under a case-insensitive "INBOX" and one missing key:
    //    the flagged mail moves (4 scans, 1 move_mails), the missing one is skipped.
    {
        let mut flagged = message(1);
        flagged.envelope.at.folder = "INBOX".into();
        flagged.envelope.flagged = true;
        flagged.envelope.subject = "Upper Inbox Flagged".into();
        let inner = Arc::new(FakeMail::new([flagged]));
        let counts = Arc::new(Counts::default());
        let core = Core::new(
            CountingMail {
                inner,
                counts: counts.clone(),
            },
            SqliteStore::in_memory().unwrap(),
            vec!["INBOX".into()],
        );
        counts.reset();
        let receipt = core
            .act(
                ActInput::Archive {
                    keys: vec!["1@fixture".into(), "missing@fixture".into()],
                    folder: "INBOX".into(),
                },
                &ctx(),
            )
            .unwrap();
        assert_eq!(receipt["incomplete"], false, "{receipt}");
        assert_eq!(counts.snapshot(), (4, 0, 0, 0, 1));
        let changes = receipt["changes"].as_array().unwrap();
        let row = |k: &str| changes.iter().find(|c| c["key"] == k).unwrap();
        assert_eq!(row("1@fixture")["outcome"], "done");
        assert_eq!(row("1@fixture")["reason"], json!(null));
        assert_eq!(
            row("1@fixture")["label"],
            "Upper Inbox Flagged — Sender <sender@example.test>"
        );
        assert_eq!(row("missing@fixture")["outcome"], "skipped");
    }

    // 4. Simulated MoveFault::ServiceAfter leaves open intents with set_id and per-email labels,
    //    returns incomplete: true, and reconciles cleanly on ActInput::Undo.
    {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let msgs: Vec<Message> = (0..5)
            .map(|i| {
                let mut m = message(i);
                m.envelope.subject = format!("Batch Subject {i}");
                m
            })
            .collect();
        let inner = Arc::new(FakeMail::new(msgs));
        inner.script(MoveFault::ServiceAfter);
        let counts = Arc::new(Counts::default());
        let set = ctx();
        {
            let core = Core::new(
                CountingMail {
                    inner: inner.clone(),
                    counts: counts.clone(),
                },
                SqliteStore::open(&db).unwrap(),
                vec![],
            );
            let keys: Vec<String> = (0..5).map(|i| format!("{i}@fixture")).collect();
            let receipt = core
                .act(
                    ActInput::Archive {
                        keys,
                        folder: "Inbox".into(),
                    },
                    &set,
                )
                .unwrap();
            assert_eq!(receipt["incomplete"], true);
            assert_eq!(counts.move_mails.load(Ordering::SeqCst), 1);
            assert_eq!(counts.read.load(Ordering::SeqCst), 0);
        }
        let store = SqliteStore::open(&db).unwrap();
        let intents = store.open_intents().unwrap();
        assert_eq!(intents.len(), 5);
        for (i, intent) in intents.iter().enumerate() {
            assert_eq!(intent.set_id.as_deref(), Some(set.set_id.as_str()));
            assert_eq!(
                intent.label.as_deref(),
                Some(format!("Batch Subject {i} — Sender <sender@example.test>").as_str())
            );
        }
        let core = Core::new(Mail(inner.clone()), store, vec![]);
        let undo = core
            .act(ActInput::Undo { set_id: set.set_id }, &ctx())
            .unwrap();
        assert_eq!(undo["incomplete"], false, "{undo}");
        assert_eq!(inner.list("Inbox", usize::MAX).unwrap().len(), 5);
        assert!(inner.list("Archive", usize::MAX).unwrap().is_empty());
    }
}

/// `[mcp] confirmation_ttl_seconds` reaches every prepared item and every instruction: the
/// server sets the window once from its validated configuration.
#[test]
fn the_configured_confirmation_window_reaches_every_prepared_item_and_instruction() {
    fn config(ttl: u64) -> stagecoach_mcp::config::Config {
        stagecoach_mcp::config::Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            public_base_url: "https://mail.example".into(),
            issuer: "https://auth.example".into(),
            jwks_url: "https://auth.example/jwks".into(),
            resource: "https://mail.example/mcp".into(),
            allowed_hosts: vec!["mail.example".into()],
            allowed_subjects: vec!["owner".into()],
            confirmation_ttl_seconds: ttl,
        }
    }
    let serve = |c: &Arc<Core>, ttl: u64| {
        let verifier = Arc::new(stagecoach_mcp::auth::JwtVerifier::new(&config(ttl)).unwrap());
        let _router = stagecoach_mcp::server::router(config(ttl), c.clone(), verifier).unwrap();
    };
    let c = Arc::new(Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let now = chrono::Utc::now().timestamp();
    let window = |c: &Arc<Core>| {
        c.send(draft(), &ctx()).unwrap()["expires_at"]
            .as_i64()
            .unwrap()
            - now
    };
    assert!((3598..=3600).contains(&window(&c)), "one hour by default");
    serve(&c, 1800);
    assert!(
        (1798..=1800).contains(&window(&c)),
        "half an hour as configured"
    );
    let shown = c.send(draft(), &ctx()).unwrap();
    assert!(shown["instructions"]
        .as_str()
        .unwrap()
        .contains("Confirmations expire in 30 minutes"));
    assert!(stagecoach_mcp::server::instructions().contains("expires in 30 minutes"));
    assert!(stagecoach_mcp::server::instructions().len() <= 1000);
    serve(&c, 86_400);
    assert!(stagecoach_mcp::server::instructions().contains("expires in 24 hours"));
    // Restore the default for the other tests of this binary.
    serve(&c, stagecoach_mcp::config::DEFAULT_CONFIRMATION_TTL);
}

/// Without a folder, `search` covers Inbox, Archive, Sent and the configured folders,
/// deduplicated, merged newest first, with a cursor that sees the same order as page one.
#[test]
fn search_without_a_folder_spans_the_filing_folders_once_and_pages_consistently() {
    let mut messages = Vec::new();
    for n in 0..30 {
        let mut m = message(n);
        let folder = match n % 5 {
            0 => "Inbox",
            1 => "Archive",
            2 => "Sent",
            3 => "Work",
            _ => "Drafts",
        };
        m.envelope.at.folder = folder.into();
        // Dates run newest for the smallest n so the merge has a clear order.
        m.envelope.date = format!("2026-11-{:02}T10:00:00Z", 28 - n % 20);
        messages.push(m);
    }
    // "Inbox" configured again: searched once, so a mail is never listed twice.
    let c = Arc::new(Core::new(
        FakeMail::new(messages),
        SqliteStore::in_memory().unwrap(),
        vec!["Work".into(), "Inbox".into()],
    ));
    let mut rows = Vec::new();
    let mut page = call(&c, "search", json!({"query":"Subject"}), &ctx()).unwrap();
    let mut steps = 0;
    loop {
        rows.extend(page["items"].as_array().unwrap().iter().map(|row| {
            (
                row["key"].as_str().unwrap().to_owned(),
                row["folder"].as_str().unwrap().to_owned(),
            )
        }));
        let Some(next) = page.get("next").cloned() else {
            break;
        };
        page = call(
            &c,
            next["tool"].as_str().unwrap(),
            next["args"].clone(),
            &ctx(),
        )
        .unwrap();
        steps += 1;
        assert!(steps < 20);
    }
    assert_eq!(
        rows.len(),
        24,
        "every filed mail once; Drafts is not a filing folder"
    );
    let keys: std::collections::HashSet<_> = rows.iter().map(|(key, _)| key.clone()).collect();
    assert_eq!(keys.len(), 24, "no mail is listed twice");
    assert!(rows.iter().all(|(_, folder)| folder != "Drafts"));
    let dates: Vec<_> = rows
        .iter()
        .map(|(key, _)| key.trim_end_matches("@fixture").parse::<usize>().unwrap())
        .collect();
    // Newest first by date: n % 20 ascending within each date group.
    let sorted_dates: Vec<_> = dates.iter().map(|n| 28 - n % 20).collect();
    assert!(
        sorted_dates.windows(2).all(|w| w[0] >= w[1]),
        "{sorted_dates:?}"
    );
    // A named folder still searches that folder alone, and an unknown one finds nothing.
    let one = call(
        &c,
        "search",
        json!({"folder":"Sent","query":"Subject"}),
        &ctx(),
    )
    .unwrap();
    assert_eq!(one["items"].as_array().unwrap().len(), 6);
    let none = call(
        &c,
        "search",
        json!({"folder":"Nowhere","query":"Subject"}),
        &ctx(),
    )
    .unwrap();
    assert_eq!(none["items"].as_array().unwrap().len(), 0);
}

/// A person's move may file mail into any folder that is real on the server, without the
/// folder being configured; a folder the server does not have is refused. Undo brings the
/// mail back, from MCP and from the terminal alike.
#[test]
fn an_explicit_move_reaches_any_real_folder_and_its_undo_needs_no_configuration() {
    let mut tenant = message(99);
    tenant.envelope.at.folder = "Projects".into();
    tenant.envelope.at.id = "tenant".into();
    let mail = Arc::new(FakeMail::new([message(1), message(2), message(3), tenant]));
    let c = Arc::new(Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    let moved = c
        .act(
            ActInput::Move {
                keys: vec!["1@fixture".into()],
                folder: "Inbox".into(),
                to: "Projects".into(),
            },
            &x,
        )
        .unwrap();
    assert_eq!(moved["incomplete"], false, "{moved}");
    assert!(mail
        .find("Projects", &MailKey("1@fixture".into()))
        .unwrap()
        .is_some());
    // A folder the server does not list is refused before anything moves.
    let refused = c
        .act(
            ActInput::Move {
                keys: vec!["2@fixture".into()],
                folder: "Inbox".into(),
                to: "Nope".into(),
            },
            &x,
        )
        .unwrap();
    assert_eq!(refused["changes"][0]["state"], "rejected", "{refused}");
    assert_eq!(
        refused["changes"][0]["reason"],
        json!("folder is not allowed; configure it before moving mail")
    );
    assert!(mail
        .find("Inbox", &MailKey("2@fixture".into()))
        .unwrap()
        .is_some());
    // Archive and trash also work from a real folder that is not configured.
    let from_projects = c
        .act(
            ActInput::Archive {
                keys: vec!["1@fixture".into()],
                folder: "Projects".into(),
            },
            &x,
        )
        .unwrap();
    assert_eq!(from_projects["incomplete"], false, "{from_projects}");
    assert!(mail
        .find("Archive", &MailKey("1@fixture".into()))
        .unwrap()
        .is_some());
    // The MCP undo walk reverses both moves without the folder being configured.
    let undone = c
        .act(
            ActInput::Undo {
                set_id: x.set_id.clone(),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(undone["incomplete"], false, "{undone}");
    assert!(mail
        .find("Inbox", &MailKey("1@fixture".into()))
        .unwrap()
        .is_some());
    // And so does the terminal undo, which keeps the stricter rules otherwise. (The
    // undone set is closed to new writes, so the second move opens its own.)
    let y = ctx();
    let again = c
        .act(
            ActInput::Move {
                keys: vec!["1@fixture".into()],
                folder: "Inbox".into(),
                to: "Projects".into(),
            },
            &y,
        )
        .unwrap();
    assert_eq!(again["incomplete"], false, "{again}");
    let via_cli = c
        .act_receipt(
            ActInput::Undo {
                set_id: y.set_id.clone(),
            },
            &Ctx::for_cli(),
        )
        .unwrap();
    assert!(!via_cli.incomplete);
    assert!(mail
        .find("Inbox", &MailKey("1@fixture".into()))
        .unwrap()
        .is_some());
}

/// Code mode exposes the agenda beside the mail tools, a failing run returns what the
/// script logged, and the relaxed budget lets a run read a whole mailbox.
#[test]
fn code_mode_exposes_agenda_returns_console_output_on_failure_and_allows_long_runs() {
    let c = Arc::new(
        Core::new(
            FakeMail::new((0..150).map(message)),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(calendar()), "UTC".into()),
    );
    let x = ctx();
    let agenda = run::execute(
        c.clone(),
        "return await agenda({date:'2026-11-25'});",
        &x,
        true,
    );
    assert!(agenda.error.is_none(), "{:?}", agenda.error);
    assert_eq!(agenda.result.as_ref().unwrap()["configured"], json!(true));
    assert!(agenda.output.is_empty());
    let failing = run::execute(
        c.clone(),
        "console.log('step 1'); console.log({a:1}); throw new Error('boom');",
        &x,
        true,
    );
    let error = failing.error.as_ref().unwrap();
    assert_eq!(error.message, "boom");
    assert_eq!(
        failing.output,
        vec!["step 1".to_owned(), "{\"a\":1}".to_owned()]
    );
    assert!(failing.incomplete);
    // More host calls than the old budget of 100: one status and 120 reads of twenty
    // envelopes each page through a whole folder.
    let long = run::execute(
        c.clone(),
        "let n = 0; let cursor; do { const r = await mail.search({folder:'Inbox',query:'',limit:20,...(cursor?{cursor}:{})}); n += r.envelopes.length; cursor = r.cursor; } while (cursor); return n;",
        &x,
        true,
    );
    assert!(long.error.is_none(), "{:?}", long.error);
    assert_eq!(long.result, Some(json!(150)));
    let help = run::execute(c.clone(), "return await help('mail.search');", &x, true);
    let help = help.result.unwrap();
    assert!(help["input"]["properties"]["folder"]["description"]
        .as_str()
        .unwrap()
        .contains("omit to search Inbox, Archive, Sent"));
    assert!(help["input"]["properties"]["limit"]["maximum"] == 500);
}

mod lookup_counting {
    use super::*;
    use stagecoach_types::anyhow_free::Result;

    #[derive(Default)]
    pub struct LookupCounts {
        pub verdict: std::sync::atomic::AtomicUsize,
        pub verdicts: std::sync::atomic::AtomicUsize,
        pub is_hands_off: std::sync::atomic::AtomicUsize,
        pub hands_off_keys: std::sync::atomic::AtomicUsize,
    }

    pub struct CountingLookupStore {
        pub inner: SqliteStore,
        pub counts: Arc<LookupCounts>,
        pub fallback_single_key: bool,
    }

    impl Store for CountingLookupStore {
        fn matter_deliveries(&self) -> Result<Vec<matter::Delivery>> {
            self.inner.matter_deliveries()
        }
        fn claim_matter_delivery(&self, id: &str, space: &str) -> Result<bool> {
            self.inner.claim_matter_delivery(id, space)
        }
        fn finish_matter_delivery(
            &self,
            delivery: &matter::Delivery,
            space: &str,
            pointer: &str,
        ) -> Result<()> {
            self.inner.finish_matter_delivery(delivery, space, pointer)
        }
        fn publish_judgment(&self, verdict: &Verdict, input: Option<&Message>) -> Result<()> {
            self.inner.publish_judgment(verdict, input)
        }
        fn matter_mail_location(&self, key: &MailKey) -> Result<Option<MoveRecord>> {
            self.inner.matter_mail_location(key)
        }
        fn matter_inputs(&self) -> Result<Vec<MatterInput>> {
            self.inner.matter_inputs()
        }
        fn finish_matter_mail(&self, key: &MailKey) -> Result<()> {
            self.inner.finish_matter_mail(key)
        }
        fn commit_matter_changes(
            &self,
            uid: &str,
            record: Option<&matter::Record>,
            change: &calendar::CalendarChange,
            settled: &[i64],
        ) -> Result<calendar::CalendarChange> {
            self.inner
                .commit_matter_changes(uid, record, change, settled)
        }
        fn matters(&self) -> Result<Vec<matter::Record>> {
            self.inner.matters()
        }
        fn matter(&self, uid: &str) -> Result<Option<matter::Record>> {
            self.inner.matter(uid)
        }
        fn matter_census(&self) -> Result<matter::MatterCensus> {
            self.inner.matter_census()
        }
        fn publish_matter_census(
            &self,
            records: &[matter::Record],
            calendars: &std::collections::BTreeSet<String>,
        ) -> Result<()> {
            self.inner.publish_matter_census(records, calendars)
        }
        fn confirm_matter_step(&self, change: &calendar::CalendarChange) -> Result<()> {
            self.inner.confirm_matter_step(change)
        }
        fn mem_lock(&self) -> Result<Box<dyn Send>> {
            self.inner.mem_lock()
        }
        fn changes(&self, set_id: Option<&str>, subject: &str) -> Result<Vec<ChangeRecord>> {
            self.inner.changes(set_id, subject)
        }
        fn pending_outbox(
            &self,
            set_id: Option<&str>,
            subject: &str,
            now: i64,
        ) -> Result<Vec<PendingOutbox>> {
            self.inner.pending_outbox(set_id, subject, now)
        }
        fn recent_set_summaries(&self, subject: &str) -> Result<Vec<RecentSetSummary>> {
            self.inner.recent_set_summaries(subject)
        }
        fn set_move_status(&self, set_id: &str) -> Result<SetMoveStatus> {
            self.inner.set_move_status(set_id)
        }
        fn sent_header(&self, key: &MailKey) -> Result<Option<Message>> {
            self.inner.sent_header(key)
        }
        fn cache_sent_header(&self, header: &Message) -> Result<()> {
            self.inner.cache_sent_header(header)
        }
        fn cache_sent_headers(&self, headers: &[Message]) -> Result<()> {
            self.inner.cache_sent_headers(headers)
        }
        fn has_sent_receipt(&self, uid: &str, key: &MailKey) -> Result<bool> {
            self.inner.has_sent_receipt(uid, key)
        }
        fn close_set(&self, set: &str, subject: &str, at: i64) -> Result<()> {
            self.inner.close_set(set, subject, at)
        }
        fn set_is_closed(&self, set: &str) -> Result<bool> {
            self.inner.set_is_closed(set)
        }
        fn insert_outbox(&self, record: &OutboxRecord) -> Result<()> {
            self.inner.insert_outbox(record)
        }
        fn replace_pending_mail(
            &self,
            original: &str,
            token_hash: &[u8],
            now: i64,
            record: &OutboxRecord,
        ) -> Result<()> {
            self.inner
                .replace_pending_mail(original, token_hash, now, record)
        }
        fn outbox(&self, id: &str) -> Result<Option<OutboxRecord>> {
            self.inner.outbox(id)
        }
        fn list_outbox(&self, set_id: Option<&str>, subject: &str) -> Result<Vec<OutboxRecord>> {
            self.inner.list_outbox(set_id, subject)
        }
        fn claim_outbox(
            &self,
            id: &str,
            subject: &str,
            token_hash: &[u8],
            now: i64,
            state: OutboxState,
        ) -> Result<bool> {
            self.inner.claim_outbox(id, subject, token_hash, now, state)
        }
        fn finish_outbox(
            &self,
            id: &str,
            expected: OutboxState,
            state: OutboxState,
            backend_id: Option<&str>,
            result: Option<&str>,
        ) -> Result<()> {
            self.inner
                .finish_outbox(id, expected, state, backend_id, result)
        }
        fn begin_calendar(&self, change: &calendar::CalendarChange) -> Result<i64> {
            self.inner.begin_calendar(change)
        }
        fn finish_calendar(&self, change: &calendar::CalendarChange) -> Result<()> {
            self.inner.finish_calendar(change)
        }
        fn calendar_change(&self, id: i64) -> Result<Option<calendar::CalendarChange>> {
            self.inner.calendar_change(id)
        }
        fn calendar_changes(&self) -> Result<Vec<calendar::CalendarChange>> {
            self.inner.calendar_changes()
        }
        fn get_setting(&self, key: &str) -> Result<Option<String>> {
            self.inner.get_setting(key)
        }
        fn put_setting(&self, key: &str, value: &str) -> Result<()> {
            self.inner.put_setting(key, value)
        }
        fn verdict(&self, key: &MailKey) -> Result<Option<Verdict>> {
            self.counts
                .verdict
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.verdict(key)
        }
        fn verdicts(
            &self,
            keys: &[MailKey],
        ) -> Result<std::collections::HashMap<MailKey, Verdict>> {
            self.counts
                .verdicts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fallback_single_key {
                let mut out = std::collections::HashMap::new();
                for key in keys {
                    if let Some(v) = self.verdict(key)? {
                        out.insert(key.clone(), v);
                    }
                }
                return Ok(out);
            }
            self.inner.verdicts(keys)
        }
        fn put_verdict(&self, v: &Verdict) -> Result<()> {
            self.inner.put_verdict(v)
        }
        fn unjudgeable(&self) -> Result<Vec<Verdict>> {
            self.inner.unjudgeable()
        }
        fn begin_move(&self, intent: MoveIntent<'_>, reverses: Option<i64>) -> Result<i64> {
            self.inner.begin_move(intent, reverses)
        }
        fn finish_move(&self, id: i64, state: MoveState) -> Result<()> {
            self.inner.finish_move(id, state)
        }
        fn record_rejected(&self, intent: MoveIntent<'_>) -> Result<i64> {
            self.inner.record_rejected(intent)
        }
        fn open_intents(&self) -> Result<Vec<MoveRecord>> {
            self.inner.open_intents()
        }
        fn get_move(&self, id: i64) -> Result<Option<MoveRecord>> {
            self.inner.get_move(id)
        }
        fn last_move(&self, key: &MailKey) -> Result<Option<MoveRecord>> {
            self.inner.last_move(key)
        }
        fn recent_moves(&self, limit: usize) -> Result<Vec<MoveRecord>> {
            self.inner.recent_moves(limit)
        }
        fn set_hands_off(&self, key: &MailKey, at: i64) -> Result<()> {
            self.inner.set_hands_off(key, at)
        }
        fn is_hands_off(&self, key: &MailKey) -> Result<bool> {
            self.counts
                .is_hands_off
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.is_hands_off(key)
        }
        fn hands_off_keys(&self, keys: &[MailKey]) -> Result<std::collections::HashSet<MailKey>> {
            self.counts
                .hands_off_keys
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fallback_single_key {
                let mut out = std::collections::HashSet::new();
                for key in keys {
                    if self.is_hands_off(key)? {
                        out.insert(key.clone());
                    }
                }
                return Ok(out);
            }
            self.inner.hands_off_keys(keys)
        }
        fn recent_corrections(&self, k: usize) -> Result<Vec<Correction>> {
            self.inner.recent_corrections(k)
        }
        fn lock(&self) -> Result<Box<dyn Send>> {
            self.inner.lock()
        }
    }
}
use lookup_counting::{CountingLookupStore, LookupCounts};

#[test]
fn status_uses_batched_verdicts_and_hands_off_lookups() {
    let n = 12usize;
    let msgs: Vec<Message> = (0..n).map(message).collect();
    let mail = Arc::new(FakeMail::new(msgs));
    let store = SqliteStore::in_memory().unwrap();
    for i in 0..n {
        let key = MailKey(format!("{i}@fixture"));
        match i % 4 {
            0 => store
                .put_verdict(&Verdict {
                    score: Some(0.1),
                    key: key.clone(),
                    body: VerdictBody::Judged {
                        kind: Kind::UserAction,
                        folder: None,
                        content_class: "general".into(),
                        suggest_delete: false,
                        next_step: format!("Act on {i}"),
                        deadline: None,
                        events: vec![],
                        attachment_unread: false,
                    },
                    model: "m".into(),
                    policy: "p".into(),
                    at: i as i64,
                })
                .unwrap(),
            1 => store
                .put_verdict(&Verdict {
                    score: Some(0.1),
                    key: key.clone(),
                    body: VerdictBody::Judged {
                        kind: Kind::Reference,
                        folder: Some("Work".into()),
                        content_class: "general".into(),
                        suggest_delete: false,
                        next_step: String::new(),
                        deadline: None,
                        events: vec![],
                        attachment_unread: false,
                    },
                    model: "m".into(),
                    policy: "p".into(),
                    at: i as i64,
                })
                .unwrap(),
            2 => store
                .put_verdict(&Verdict {
                    score: None,
                    key: key.clone(),
                    body: VerdictBody::Unjudgeable {
                        error: "parse error".into(),
                        fail_count: 1,
                        retry_after: 100,
                    },
                    model: "m".into(),
                    policy: "p".into(),
                    at: i as i64,
                })
                .unwrap(),
            _ => {}
        }
        if i % 3 == 0 {
            store.set_hands_off(&key, 50 + i as i64).unwrap();
        }
    }

    let counts = Arc::new(LookupCounts::default());
    let core = Core::new(
        Mail(mail),
        CountingLookupStore {
            inner: store,
            counts: counts.clone(),
            fallback_single_key: false,
        },
        vec!["Work".into()],
    );
    let out = core
        .status(
            StatusInput {
                group: None,
                limit: None,
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(out.inbox_total, n);
    assert_eq!(counts.verdicts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        counts
            .hands_off_keys
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(counts.verdict.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(
        counts
            .is_hands_off
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[test]
#[ignore = "manual 2k-inbox status micro-benchmark"]
fn benchmark_status_2k_inbox() {
    use std::time::Instant;

    let n = 2_000usize;
    let msgs: Vec<Message> = (0..n).map(message).collect();
    let mail = Arc::new(FakeMail::new(msgs));
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("status_2k.db");
    {
        let store = SqliteStore::open(&db_path).unwrap();
        for i in 0..n {
            let key = MailKey(format!("{i}@fixture"));
            store
                .put_verdict(&Verdict {
                    score: Some(0.1),
                    key: key.clone(),
                    body: VerdictBody::Judged {
                        kind: if i % 5 == 0 {
                            Kind::UserAction
                        } else {
                            Kind::Reference
                        },
                        folder: Some("Work".into()),
                        content_class: "general".into(),
                        suggest_delete: false,
                        next_step: if i % 5 == 0 {
                            format!("Follow up {i}")
                        } else {
                            String::new()
                        },
                        deadline: None,
                        events: vec![],
                        attachment_unread: false,
                    },
                    model: "m".into(),
                    policy: "p".into(),
                    at: i as i64,
                })
                .unwrap();
            if i % 4 == 0 {
                store.set_hands_off(&key, 50 + i as i64).unwrap();
            }
        }
    }

    let iters = 5usize;
    let mut baseline_us = Vec::with_capacity(iters);
    let mut baseline_json = String::new();
    let mut baseline_queries = 0usize;
    {
        let counts = Arc::new(LookupCounts::default());
        let core = Core::new(
            Mail(mail.clone()),
            CountingLookupStore {
                inner: SqliteStore::open(&db_path).unwrap(),
                counts: counts.clone(),
                fallback_single_key: true,
            },
            vec!["Work".into()],
        );
        for _ in 0..iters {
            counts.verdict.store(0, std::sync::atomic::Ordering::SeqCst);
            counts
                .is_hands_off
                .store(0, std::sync::atomic::Ordering::SeqCst);
            let t = Instant::now();
            let out = core
                .status(
                    StatusInput {
                        group: None,
                        limit: None,
                    },
                    &ctx(),
                )
                .unwrap();
            baseline_us.push(t.elapsed().as_micros());
            baseline_queries = counts.verdict.load(std::sync::atomic::Ordering::SeqCst)
                + counts
                    .is_hands_off
                    .load(std::sync::atomic::Ordering::SeqCst);
            baseline_json = serde_json::to_string(&out).unwrap();
        }
    }
    baseline_us.sort_unstable();

    let mut batched_us = Vec::with_capacity(iters);
    let mut batched_json = String::new();
    let mut batched_counts = (0usize, 0usize, 0usize, 0usize);
    {
        let counts = Arc::new(LookupCounts::default());
        let core = Core::new(
            Mail(mail),
            CountingLookupStore {
                inner: SqliteStore::open(&db_path).unwrap(),
                counts: counts.clone(),
                fallback_single_key: false,
            },
            vec!["Work".into()],
        );
        for _ in 0..iters {
            counts.verdict.store(0, std::sync::atomic::Ordering::SeqCst);
            counts
                .verdicts
                .store(0, std::sync::atomic::Ordering::SeqCst);
            counts
                .is_hands_off
                .store(0, std::sync::atomic::Ordering::SeqCst);
            counts
                .hands_off_keys
                .store(0, std::sync::atomic::Ordering::SeqCst);
            let t = Instant::now();
            let out = core
                .status(
                    StatusInput {
                        group: None,
                        limit: None,
                    },
                    &ctx(),
                )
                .unwrap();
            batched_us.push(t.elapsed().as_micros());
            batched_counts = (
                counts.verdicts.load(std::sync::atomic::Ordering::SeqCst),
                counts
                    .hands_off_keys
                    .load(std::sync::atomic::Ordering::SeqCst),
                counts.verdict.load(std::sync::atomic::Ordering::SeqCst),
                counts
                    .is_hands_off
                    .load(std::sync::atomic::Ordering::SeqCst),
            );
            batched_json = serde_json::to_string(&out).unwrap();
        }
    }
    batched_us.sort_unstable();

    assert_eq!(baseline_json, batched_json);
    assert_eq!(batched_counts, (1, 1, 0, 0));
    let expected_sqlite_chunks = 2 * n.div_ceil(500);
    eprintln!(
        "mcp status 2k inbox: baseline_queries={baseline_queries} median={}us | \
         batched_sqlite_queries={expected_sqlite_chunks} median={}us",
        baseline_us[iters / 2],
        batched_us[iters / 2],
    );
}
