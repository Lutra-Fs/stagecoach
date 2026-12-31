mod support;
use serde_json::{json, Value};
use stagecoach_journal::testing::FakeMail;
use stagecoach_mcp::{core::Core, output, run};
use stagecoach_store::SqliteStore;
use std::sync::Arc;
use support::*;

#[test]
fn clip_obeys_json_budget_and_utf8() {
    for text in ["é".repeat(100), "\"\n".repeat(100), "界".repeat(100)] {
        let clipped = output::clip(&text, 30);
        assert!(clipped.ends_with('…'));
        assert!(serde_json::to_string(&clipped).unwrap().len() <= 30);
    }
}

/// Every truncated result carries a ready-to-use `next` in both channels.
#[test]
fn every_truncated_result_names_a_valid_next_call() {
    let mut m = message(1);
    m.envelope.subject = "x".repeat(60000);
    m.body_text = "b".repeat(20_000);
    let c = Arc::new(Core::new(
        FakeMail::new([m]),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    for (tool, args) in [
        ("status", json!({})),
        ("search", json!({"folder":"Inbox","query":""})),
        ("read", json!({"folder":"Inbox","key":"1@fixture"})),
        ("query", json!({"source":"return 'x'.repeat(60000);"})),
    ] {
        let owner = ctx();
        let f = stagecoach_mcp::registry::registry()
            .into_iter()
            .find(|f| f.name == tool)
            .unwrap();
        let raw = (f.handler)(&c, args.clone(), &owner).unwrap();
        let outcome = f
            .outcome_scoped(&args, raw, &c.output_scope(&owner.subject))
            .unwrap();
        let value = serde_json::to_value(&outcome).unwrap();
        assert_eq!(
            value["truncated"], true,
            "known clipped fixture was not marked: {tool}"
        );
        let next = value["next"].as_object().expect("next call");
        let name = next["tool"].as_str().unwrap();
        // The advertised call must be valid under the target tool's own input schema.
        let target = stagecoach_mcp::registry::registry()
            .into_iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("unknown continuation tool {name}"));
        let next_args = next["args"].clone();
        if next_args.get("_page").is_some() {
            assert_eq!(target.effect, stagecoach_mcp::registry::Effect::Read);
        } else {
            jsonschema_check(&target.input_schema, &next_args);
        }
        let mut page = call(&c, name, next_args, &owner).unwrap();
        let mut body = String::new();
        if tool == "read" {
            body.push_str(
                value["untrusted_mail"]["body_text"]
                    .as_str()
                    .unwrap()
                    .strip_suffix('…')
                    .unwrap(),
            );
        }
        let mut fragments = String::new();
        for _ in 0..30 {
            match page["view"].as_str().unwrap() {
                "read" => {
                    assert_eq!(page["untrusted_mail"]["headers"]["key"], "1@fixture");
                    body.push_str(
                        page["untrusted_mail"]["body_text"]
                            .as_str()
                            .unwrap()
                            .trim_end_matches('…'),
                    );
                }
                "fragment" => fragments.push_str(page["value"].as_str().unwrap()),
                "code" => assert!(page.get("next").is_some()),
                view => panic!("unexpected recovery view {view}"),
            }
            let Some(n) = page.get("next") else { break };
            page = call(&c, n["tool"].as_str().unwrap(), n["args"].clone(), &owner).unwrap();
        }
        assert!(page.get("next").is_none());
        if tool == "query" {
            assert_eq!(
                serde_json::from_str::<String>(&fragments).unwrap(),
                "x".repeat(60000)
            );
        } else {
            assert_eq!(body, "b".repeat(20000));
            assert_eq!(
                serde_json::from_str::<Value>(&fragments).unwrap()["subject"],
                "x".repeat(60000)
            );
        }
        let text = outcome.content(tool);
        assert!(
            text.contains(&format!("{name}({})", next["args"])),
            "{tool} content lacks the next call: {text}"
        );
    }
}

fn jsonschema_check(schema: &Value, args: &Value) {
    // Minimal structural validation: object args whose properties the schema knows.
    let Some(props) = schema["properties"].as_object() else {
        return;
    };
    let required = schema["required"].as_array();
    if let Some(map) = args.as_object() {
        for key in map.keys() {
            assert!(
                props.contains_key(key),
                "unknown property {key} in continuation"
            );
        }
        for key in required.into_iter().flatten() {
            assert!(
                map.contains_key(key.as_str().unwrap()),
                "required property missing: {key}"
            );
        }
    } else if required.is_some() {
        panic!("continuation args must be an object");
    }
}

/// A key longer than a group's whole share (18,800 bytes): the row is deferred whole, every
/// other row stays reachable, and the cursor advances.
#[test]
fn long_identity_row_is_deferred_whole_and_neighbours_are_shown() {
    let mut huge = message(0);
    huge.envelope.key.0 = "!".repeat(30_000);
    let c = Arc::new(Core::new(
        FakeMail::new(std::iter::once(huge).chain((1..20).map(message))),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let first = call(&c, "status", json!({}), &ctx()).unwrap();
    // One live group takes the whole share: the first page may use most of the status budget.
    assert!(first.to_string().len() < 36_000);
    let group = &first["groups"]["pending_classification"];
    assert_eq!(group["total"], 20);
    // No row is silently dropped: the oversized one continues, the rest are shown.
    assert!(group["truncated"] == true);
    let shown: Vec<&str> = group["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["key"].as_str().unwrap())
        .collect();
    assert!(
        shown.contains(&"1@fixture"),
        "ordinary row hidden: {shown:?}"
    );
    let next = first["next"].as_object().unwrap();
    let page = call(
        &c,
        next["tool"].as_str().unwrap(),
        next["args"].clone(),
        &ctx(),
    )
    .unwrap();
    // The deferred row arrives whole: its full key is usable for `read`.
    assert_eq!(page["view"], "row");
    assert_eq!(page["value"]["key"], "!".repeat(30_000));
    // status group pages always advance even with one huge row.
    {
        let mut huge = message(0);
        huge.envelope.key.0 = "!".repeat(3_000);
        let mut other = message(1);
        other.envelope.subject = "s".repeat(200);
        let c = Arc::new(Core::new(
            FakeMail::new([huge, other]),
            SqliteStore::in_memory().unwrap(),
            vec![],
        ));
        let first = call(&c, "status", json!({}), &ctx()).unwrap();
        // Progress: at least one row is shown even though one row exceeds its share.
        let items = first["groups"]["pending_classification"]["items"]
            .as_array()
            .unwrap();
        assert!(!items.is_empty(), "no progress: {first}");
        // The remaining rows are reachable through the cursor or the continuation.
        let mut seen: Vec<String> = items
            .iter()
            .map(|r| r["key"].as_str().unwrap().into())
            .collect();
        let mut page = first;
        let mut steps = 0;
        while let Some(next) = page.get("next").cloned() {
            page = call(
                &c,
                next["tool"].as_str().unwrap(),
                next["args"].clone(),
                &ctx(),
            )
            .unwrap();
            if let Some(rows) = page["groups"]["pending_classification"]["items"].as_array() {
                for r in rows {
                    seen.push(r["key"].as_str().unwrap().into());
                }
            }
            if let Some(key) = page["value"]["key"].as_str() {
                seen.push(key.into());
            }
            steps += 1;
            assert!(steps < 30, "continuation did not terminate");
        }
        assert!(
            seen.iter().any(|k| k == &"!".repeat(3_000)),
            "huge row lost"
        );
        assert!(seen.iter().any(|k| k == "1@fixture"), "ordinary row lost");
    }
}

#[test]
fn sixty_kilobyte_subject_in_search_and_read_is_clipped_with_recovery() {
    let mut m = message(1);
    m.envelope.subject = "x".repeat(60_000);
    let c = Arc::new(Core::new(
        FakeMail::new([m]),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let row = call(&c, "search", json!({"folder":"Inbox","query":""}), &ctx()).unwrap();
    let subject = row["items"][0]["subject"].as_str().unwrap();
    assert!(subject.ends_with('…') && subject.len() < 1_000);
    let next = &row["items"][0]["next"];
    assert_eq!(
        next["tool"], "read",
        "clipped subject must name its recovery call"
    );
    let whole = call(&c, "read", next["args"].clone(), &ctx()).unwrap();
    // `read` also clips a 60 KB subject for display; the whole text is recovered through its
    // own continuation (query), because writes never take subjects from display text.
    let headers = &whole["untrusted_mail"]["headers"];
    assert!(headers["subject"].as_str().unwrap().ends_with('…'));
    let read_next = whole["next"]
        .as_object()
        .expect("read names a recovery call");
    assert_eq!(read_next["tool"], "query");
    let recovered = call(&c, "query", read_next["args"].clone(), &ctx()).unwrap();
    // The query return value is one value; the fragments after the first page re-deliver it
    // whole, so count the x run from the fragments (the first page is a prefix of them).
    let mut text = String::new();
    let mut page = recovered;
    let mut steps = 0;
    while let Some(next) = page.get("next").cloned() {
        page = call(
            &c,
            next["tool"].as_str().unwrap(),
            next["args"].clone(),
            &ctx(),
        )
        .unwrap();
        text.push_str(page["value"].as_str().unwrap_or_default());
        steps += 1;
        assert!(steps < 40);
    }
    // The source returns the whole header fields; only the subject carries the x run.
    assert_eq!(
        text.matches('x').count(),
        60_000,
        "recovered: {}",
        &text[..text.len().min(200)]
    );
    let mut m = message(1);
    m.envelope.subject = "x".repeat(60000);
    let c = Arc::new(Core::new(
        FakeMail::new([m]),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    let searched = call(&c, "search", json!({"folder":"Inbox","query":""}), &x).unwrap();
    // Display text is clipped; the row keeps its identity and a recovery call.
    assert!(searched["items"][0]["subject"]
        .as_str()
        .unwrap()
        .ends_with('…'));
    assert!(searched["items"][0]["next"]
        .as_object()
        .is_some_and(|n| n["tool"] == "read"));
    // clipped sender is reported by search and status without long subjects.
    {
        let mut m = message(1);
        m.envelope.from_name = "n".repeat(500);
        let c = Arc::new(Core::new(
            FakeMail::new([m]),
            SqliteStore::in_memory().unwrap(),
            vec![],
        ));
        for (tool, args) in [
            ("status", json!({})),
            ("search", json!({"folder":"Inbox","query":""})),
        ] {
            let v = call(&c, tool, args, &ctx()).unwrap();
            assert_eq!(v["truncated"], true);
            assert_eq!(v["next"]["tool"], "read");
        }
    }
}

/// A week of long Teams descriptions: every event stays visible with a recovery call.
#[test]
fn teams_week_shows_every_event_with_a_description_recovery_call() {
    let b = calendar();
    for i in 0..15 {
        let mut e = event();
        e.id = format!("event-{i}");
        e.uid = format!("uid-{i}");
        e.description = Some("Teams meeting instructions ".repeat(250));
        b.events.borrow_mut().push(e);
    }
    b.events.borrow_mut()[0].description = Some("x".repeat(60_000));
    let c = Arc::new(
        Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(b), "UTC".into()),
    );
    let v = call(
        &c,
        "agenda",
        json!({"date":"2026-11-15","view":"week"}),
        &ctx(),
    )
    .unwrap();
    assert_eq!(v["events"]["items"].as_array().unwrap().len(), 15);
    assert!(v.to_string().len() < 24_000);
    let first = &v["events"]["items"][0];
    assert!(first["description"].as_str().unwrap().ends_with('…'));
    let next = first["next"]
        .as_object()
        .expect("description recovery call");
    assert_eq!(next["tool"], "query");
    // Following it recovers the whole description through `calendar.get`.
    let recovered = call(&c, "query", next["args"].clone(), &ctx()).unwrap();
    let text = serde_json::to_string(&recovered["result"]).unwrap();
    assert!(
        text.contains(&"x".repeat(100)),
        "description not recovered: {text}"
    );
    let mut e = event();
    e.description = Some("x".repeat(60000));
    let b = calendar();
    b.events.borrow_mut().push(e);
    let c = Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )
    .with_calendar(Box::new(b), "UTC".into());
    let raw = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
            serde_json::from_value(json!({"date":"2026-11-15"})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let output = support::render("agenda", &json!({"date":"2026-11-15"}), raw).unwrap();
    assert!(output.page.truncated);
    // code mode read of large event returns only the title.
    {
        let b = calendar();
        let mut e = event();
        e.id = "event-0".into();
        e.uid = "uid-0".into();
        e.description = Some("x".repeat(60_000));
        b.events.borrow_mut().push(e);
        let c = Arc::new(
            Core::new(
                FakeMail::default(),
                SqliteStore::in_memory().unwrap(),
                vec![],
            )
            .with_calendar(Box::new(b), "UTC".into()),
        );
        let r = run::execute(
            c,
            "const r=await calendar.get({calendar:'personal',id:'event-0'}); if(r.object.events[0].description.length!==60000) throw Error('clipped'); return r.object.events[0].title;",
            &ctx(),
            true,
        );
        assert!(r.error.is_none(), "{}", serde_json::to_value(&r).unwrap());
        assert_eq!(r.result.unwrap(), "Event");
    }
    // agenda capabilities and all clipped fields have recovery.
    {
        let b = calendar();
        let mut e = event();
        e.description = Some("d".repeat(500));
        b.events.borrow_mut().push(e);
        let c = Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(b), "UTC".into());
        let args = json!({"date":"2026-11-15"});
        let out = wire(
            "agenda",
            args.clone(),
            c.calendar_read(stagecoach_mcp::calendar::ReadRequest::Agenda(
                serde_json::from_value(args).unwrap(),
            ))
            .unwrap()
            .into_value()
            .unwrap(),
        );
        let v = serde_json::to_value(out).unwrap();
        assert_eq!(v["configured"], true);
        assert_eq!(v["week_available"], true);
        assert_eq!(v["truncated"], true);
        assert_eq!(v["events"]["items"][0]["next"]["tool"], "query");
    }
}

/// A reply uses the original headers, and every draft preview links to the full saved body.
#[test]
fn reply_draft_recovers_the_full_authoritative_body() {
    let schema = stagecoach_mcp::registry::registry()
        .into_iter()
        .find(|f| f.name == "changes")
        .unwrap()
        .tool()
        .output_schema
        .unwrap();
    let property_names = serde_json::to_string(&schema).unwrap();
    assert!(property_names.contains("\"body_next\""));
    assert!(!property_names.contains("\"body_truncated\""));
    // Longer than one body part (16,000 bytes), so every draft preview links to the rest.
    let body = "B".repeat(40_000);
    for reply in [false, true] {
        let mut m = message(1);
        m.envelope.subject = "x".repeat(200);
        let mail = Arc::new(FakeMail::new([m]));
        let c = Arc::new(Core::new(
            Mail(mail.clone()),
            SqliteStore::in_memory().unwrap(),
            vec![],
        ));
        let x = ctx();
        let args = if reply {
            json!({"reply_key":"1@fixture","reply_folder":"Inbox","to":"","subject":"","body":body})
        } else {
            json!({"to":"person@example.test","subject":"Hello","body":body})
        };
        let draft = call(&c, "draft", args, &x).unwrap();
        let item = &draft["items"]["items"][0];
        let shown = item["body"].as_str().unwrap();
        assert!(shown.ends_with('…') && shown.len() < body.len());
        assert!(item.get("body_truncated").is_none());
        let mut next = Some(item["body_next"].as_object().unwrap().clone());
        let mut full = String::new();
        for _ in 0..10 {
            let Some(n) = next.take() else { break };
            let page = call(&c, n["tool"].as_str().unwrap(), n["args"].clone(), &x).unwrap();
            full.push_str(page["value"].as_str().unwrap());
            next = page["next"].as_object().cloned();
        }
        assert!(next.is_none());
        assert_eq!(full, body);
        let saved = mail.saved();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].body, full);
        if reply {
            assert_eq!(saved[0].subject, format!("Re: {}", "x".repeat(200)));
            assert_eq!(saved[0].to, "sender@example.test");
        }
    }
    // authoritative pending body is reassembled under the wire budget.
    {
        let c = Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        );
        let mut raw = c.send(support::draft(), &ctx()).unwrap();
        let body = "\"\n界".repeat(12000);
        raw["body"] = json!(body);
        raw["editable"] = json!(true);
        let out = wire("apply", json!({}), raw);
        let v = serde_json::to_value(out).unwrap();
        let mut next = Some(v["items"]["items"][0]["body_next"].clone());
        let mut full = String::new();
        while let Some(n) = next {
            let Some(output::Resolution::Output(p)) =
                output::resolve("changes", &n["args"], "wire-fixture").unwrap()
            else {
                panic!()
            };
            assert!(p.wire_bytes("changes") <= 24000);
            let v = serde_json::to_value(p).unwrap();
            full.push_str(v["value"].as_str().unwrap());
            next = v.get("next").cloned();
            assert!(full.len() <= body.len());
        }
        assert_eq!(full, body);
    }
}

#[test]
fn stale_moves_are_typed_noops_and_do_not_abort_the_batch() {
    use stagecoach_types::Store;
    let mut archived = message(1);
    archived.envelope.at.folder = "Archive".into();
    let mut flagged = message(2);
    flagged.envelope.flagged = true;
    let store = SqliteStore::in_memory().unwrap();
    store.set_hands_off(&message(3).envelope.key, 1).unwrap();
    // Mail 5 already sits in Archive under the same key: a duplicate destination is the
    // refusal (flagged mail moves on request; hands-off is a rule for automation only).
    let mut duplicate = message(5);
    duplicate.envelope.at.folder = "Archive".into();
    duplicate.envelope.at.id = "dup-5".into();
    let c = Arc::new(Core::new(
        FakeMail::new([
            archived,
            flagged,
            message(3),
            message(4),
            message(5),
            duplicate,
        ]),
        store,
        vec![],
    ));
    let context = ctx();
    let args = json!({"action":"archive","folder":"Inbox","keys":["1@fixture","gone@fixture","2@fixture","3@fixture","4@fixture","5@fixture"]});
    let f = stagecoach_mcp::registry::registry()
        .into_iter()
        .find(|f| f.name == "act")
        .unwrap();
    let raw = (f.handler)(&c, args.clone(), &context).unwrap();
    let output = f
        .outcome_scoped(&args, raw, &c.output_scope(&context.subject))
        .unwrap();
    assert!(!output.ok);
    assert!(output.content("act").contains("duplicate"));
    let v = serde_json::to_value(output).unwrap();
    for (key, state) in [
        ("1@fixture", "done"),
        ("gone@fixture", "skipped"),
        ("2@fixture", "done"),
        ("3@fixture", "done"),
        ("4@fixture", "done"),
        ("5@fixture", "refused"),
    ] {
        let row = v["changes"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["key"] == key)
            .unwrap();
        assert_eq!(row["outcome"], state);
    }
    let history = call(&c, "changes", json!({"set_id":context.set_id}), &context).unwrap();
    assert_eq!(history["ok"], true);
    assert!(history["changes"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r.get("reason").is_none()));
    // only gone or already moved items are successful calls.
    {
        let mut archived = message(1);
        archived.envelope.at.folder = "Archive".into();
        let c = Arc::new(Core::new(
            FakeMail::new([archived]),
            SqliteStore::in_memory().unwrap(),
            vec![],
        ));
        let v = call(
            &c,
            "act",
            json!({"action":"archive","folder":"Inbox","keys":["1@fixture","gone@fixture"]}),
            &ctx(),
        )
        .unwrap();
        assert_eq!(v["ok"], true);
    }
}

#[test]
fn large_query_arguments_never_enter_continuation_wire_output() {
    let c = Arc::new(Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let context = ctx();
    let args = json!({"source":format!("/*{}*/return 'x'.repeat(100000);","c".repeat(60000))});
    let f = stagecoach_mcp::registry::registry()
        .into_iter()
        .find(|f| f.name == "query")
        .unwrap();
    let raw = (f.handler)(&c, args.clone(), &context).unwrap();
    let scope = c.output_scope(&context.subject);
    let output = f.outcome_scoped(&args, raw, &scope).unwrap();
    assert!(output.wire_bytes("query") <= 24_000);
    let next = output.page.next.clone().unwrap();
    assert!(next.args.to_string().len() < 150);
    assert!(output::resolve("query", &next.args, &c.output_scope("another owner")).is_err());
    let other = Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    );
    assert!(output::resolve("query", &next.args, &other.output_scope(&context.subject)).is_err());
    // The full return value is recoverable from the fragments: they re-deliver the whole value
    // in order (the first page is a prefix of them, not an additional piece).
    let mut whole = String::new();
    let mut page = serde_json::to_value(output).unwrap();
    let mut steps = 0;
    while let Some(next) = page.get("next").cloned() {
        page = call(
            &c,
            next["tool"].as_str().unwrap(),
            next["args"].clone(),
            &context,
        )
        .unwrap();
        assert!(page.to_string().len() < 24_000);
        whole.push_str(page["value"].as_str().unwrap_or_default());
        steps += 1;
        assert!(steps < 40);
    }
    let parsed: Value = serde_json::from_str(&whole).unwrap();
    assert_eq!(parsed, json!("x".repeat(100_000)));
}

#[test]
fn clipped_search_fields_do_not_hide_the_next_backend_page() {
    let messages = (0..25).map(|i| {
        let mut m = message(i);
        m.envelope.subject = "s".repeat(200);
        m
    });
    let c = Arc::new(Core::new(
        FakeMail::new(messages),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let context = ctx();
    let mut page = call(&c, "search", json!({"folder":"Inbox","query":""}), &context).unwrap();
    let keys = |page: &Value| {
        page["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| row["key"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let mut rows = keys(&page);
    let mut steps = 0;
    while let Some(next) = page.get("next").cloned() {
        page = call(
            &c,
            next["tool"].as_str().unwrap(),
            next["args"].clone(),
            &context,
        )
        .unwrap();
        rows.extend(keys(&page));
        steps += 1;
        assert!(steps < 40);
    }
    let mut ids: Vec<_> = (0..25).map(|i| i.to_string()).collect();
    ids.sort_by(|a, b| b.cmp(a));
    assert_eq!(
        rows,
        ids.into_iter()
            .map(|id| format!("{id}@fixture"))
            .collect::<Vec<_>>()
    );
    let mut messages: Vec<_> = (0..150).map(message).collect();
    messages[0].body_text = "é".repeat(30000);
    let c = Arc::new(Core::new(
        FakeMail::new(messages),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    let v = call(&c, "search", json!({"folder":"Inbox","query":""}), &x).unwrap();
    assert_eq!(v["items"].as_array().unwrap().len(), 20);
    assert_eq!(v["next"]["args"]["cursor"], "20");
    // The limit is capped at 500; the output edge pages by bytes regardless.
    assert!(call(
        &c,
        "search",
        json!({"folder":"Inbox","query":"","limit":501}),
        &x
    )
    .is_err());
    let wide = call(
        &c,
        "search",
        json!({"folder":"Inbox","query":"","limit":500}),
        &x,
    )
    .unwrap();
    let shown = wide["items"].as_array().unwrap().len();
    assert!(
        shown > 20 && shown <= 500 && wide["next"].is_object(),
        "the edge packs rows to its byte budget and pages the rest: {shown}"
    );
}

#[test]
fn many_pending_confirmations_are_paged_not_failed() {
    let c = Arc::new(Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let mut owner = ctx();
    owner.set_id = "s".repeat(1100);
    // Forty items of ~1.2 KB: the first page shows a pageful, and the rest need more than one
    // packed continuation page at the item budget.
    const PENDING: usize = 40;
    let mut expected = Vec::new();
    for _ in 0..PENDING {
        expected.push(
            c.send(draft(), &owner).unwrap()["pending_id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let first = call(&c, "changes", json!({}), &owner).unwrap();
    assert_eq!(first["ok"], true);
    assert!(first.to_string().len() < 48_000);
    let pending = &first["pending"];
    assert_eq!(pending["total"], PENDING);
    let mut ids: Vec<_> = pending["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["pending_id"].as_str().unwrap().to_owned())
        .collect();
    assert!(!ids.is_empty() && ids.len() < PENDING);
    let mut next = Some(pending["next"].as_object().unwrap().clone());
    let mut pages = 0;
    let mut packed = 0;
    while let Some(n) = next {
        let p = call(&c, n["tool"].as_str().unwrap(), n["args"].clone(), &owner).unwrap();
        assert!(p.to_string().len() < 48_000);
        // Rows arrive packed to the item budget, several per page once they fit together.
        let rows = rows_of(&p);
        assert!(
            !rows.is_empty(),
            "a continuation page always delivers a row: {p}"
        );
        assert_eq!(p["shown"].as_u64(), Some(rows.len() as u64));
        for row in &rows {
            ids.push(row["pending_id"].as_str().unwrap().to_owned());
        }
        assert!(ids.len() <= PENDING);
        packed += rows.len();
        next = p["next"].as_object().cloned();
        pages += 1;
        assert!(pages < 10);
    }
    assert!(
        pages >= 2 && pages < packed,
        "{packed} deferred rows came in {pages} pages"
    );
    assert_eq!(ids.len(), PENDING, "every pending item exactly once");
    ids.sort();
    expected.sort();
    assert_eq!(ids, expected);
}

/// Attachment names are display text: clipped in the row, never treated as oversized identities.
#[test]
fn attachment_names_are_display_text() {
    let mut m = message(1);
    let names = ["x".repeat(60_000), "normal.txt".into()];
    m.attachments = names
        .iter()
        .map(|filename| {
            serde_json::from_value(
                json!({"filename":filename,"content_type":"text/plain","text":null}),
            )
            .unwrap()
        })
        .collect();
    let c = Arc::new(Core::new(
        FakeMail::new([m]),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let first = call(
        &c,
        "read",
        json!({"key":"1@fixture","folder":"Inbox"}),
        &ctx(),
    )
    .unwrap();
    let shown = first["untrusted_mail"]["attachment_names"]
        .as_array()
        .unwrap();
    assert_eq!(shown.len(), 2, "both attachments stay represented");
    assert_eq!(shown[1], "normal.txt");
    // Clipping is reported, with a way to list the names exactly.
    let f = stagecoach_mcp::registry::registry()
        .into_iter()
        .find(|f| f.name == "read")
        .unwrap();
    let outcome = f
        .outcome_scoped(
            &json!({"key":"1@fixture","folder":"Inbox"}),
            fixture_result(
                f.name,
                (f.handler)(&c, json!({"key":"1@fixture","folder":"Inbox"}), &ctx()).unwrap(),
            )
            .unwrap(),
            &c.output_scope(&ctx().subject),
        )
        .unwrap();
    assert!(outcome
        .content("read")
        .contains("attachment name is clipped"));
}

// Check the serialized server shape, including duplicate keys (Value would silently erase them).
fn wire(tool: &str, args: Value, raw: impl Into<Fixture>) -> output::Outcome {
    let f = stagecoach_mcp::registry::registry()
        .into_iter()
        .find(|f| f.name == tool)
        .unwrap();
    let out = f
        .outcome_scoped(&args, fixture_result(f.name, raw).unwrap(), "wire-fixture")
        .unwrap();
    struct Unique;
    impl<'de> serde::de::Visitor<'de> for Unique {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("unique root keys")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            let mut keys = std::collections::BTreeSet::new();
            while let Some((key, _)) = map.next_entry::<String, Value>()? {
                assert!(keys.insert(key.clone()), "duplicate root field {key}");
            }
            Ok(())
        }
    }
    let serialized = serde_json::to_string(&out).unwrap();
    serde::Deserializer::deserialize_map(
        &mut serde_json::Deserializer::from_str(&serialized),
        Unique,
    )
    .unwrap();
    assert!(out.wire_bytes(tool) <= 48_000);
    out
}

#[test]
fn deferred_search_rows_precede_the_opaque_backend_cursor() {
    let rows: Vec<_> = (0..100)
        .map(|n| {
            let mut m = message(n);
            m.envelope.subject = "s".repeat(150);
            m.envelope
        })
        .collect();
    let out = wire(
        "search",
        json!({"folder":"Inbox","query":""}),
        json!({"envelopes": rows,"cursor":"backend-token"}),
    );
    let v = serde_json::to_value(&out).unwrap();
    let mut keys: Vec<_> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["key"].as_str().unwrap().to_owned())
        .collect();
    let mut next = out.page.next;
    loop {
        let n = next.expect("deferred rows hand off to the backend cursor");
        if n.args.get("_page").is_none() {
            assert_eq!(n.args["cursor"], "backend-token");
            break;
        }
        let Some(output::Resolution::Output(p)) =
            output::resolve(&n.tool, &n.args, "wire-fixture").unwrap()
        else {
            panic!()
        };
        let v = serde_json::to_value(&p).unwrap();
        // Deferred rows come several to a page, as many as fit the item budget.
        let rows = rows_of(&v);
        assert!(!rows.is_empty(), "a page without rows cannot advance: {v}");
        for row in &rows {
            keys.push(row["key"].as_str().unwrap().into());
        }
        next = p.page.next;
        assert!(keys.len() <= 100);
    }
    assert_eq!(
        keys,
        (0..100).map(|n| format!("{n}@fixture")).collect::<Vec<_>>()
    );
}

#[test]
fn read_parts_preserve_escape_heavy_and_boundary_bodies() {
    for body in [
        "x".repeat(5999),
        "\"\\\n界…".repeat(3000),
        "é".repeat(30000),
        "b".repeat(20000),
    ] {
        let mut m = message(1);
        m.body_text = body.clone();
        let c = Arc::new(Core::new(
            FakeMail::new([m]),
            SqliteStore::in_memory().unwrap(),
            vec![],
        ));
        let x = ctx();
        let mut args = json!({"key":"1@fixture","folder":"Inbox"});
        let mut full = String::new();
        for _ in 0..30 {
            let p = call(&c, "read", args, &x).unwrap();
            assert!(p.to_string().len() < 24000);
            let text = p["untrusted_mail"]["body_text"].as_str().unwrap();
            if let Some(n) = p.get("next") {
                full.push_str(text.strip_suffix('…').unwrap());
                assert_eq!(n["tool"], "read");
                assert_eq!(n["args"]["part"], full.len().to_string());
                args = n["args"].clone();
            } else {
                full.push_str(text);
                break;
            }
        }
        assert_eq!(full, body);
    }
}

#[test]
fn code_metadata_survives_wire_fallback_and_fragments_are_repeatable() {
    let result = json!("\"\\\n".repeat(30000));
    let out = wire(
        "run",
        json!({}),
        json!({"set_id":"writes-before-error","error":{"kind":"Exception","message":"script failed"},"result":result,"incomplete":true}),
    );
    let v = serde_json::to_value(&out).unwrap();
    assert_eq!(v["set_id"], "writes-before-error");
    assert_eq!(v["error"]["kind"], "Exception");
    assert_eq!(v["error"]["message"], "script failed");
    assert!(!out.ok);
    let first = out.page.next.clone().unwrap();
    let mut next = Some(first.clone());
    let mut whole = String::new();
    while let Some(n) = next {
        let Some(output::Resolution::Output(p)) =
            output::resolve(&n.tool, &n.args, "wire-fixture").unwrap()
        else {
            panic!()
        };
        let Some(output::Resolution::Output(retry)) =
            output::resolve(&n.tool, &n.args, "wire-fixture").unwrap()
        else {
            panic!()
        };
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            serde_json::to_value(retry).unwrap()
        );
        assert!(p.wire_bytes(&n.tool) <= 24000);
        let v = serde_json::to_value(&p).unwrap();
        whole.push_str(v["value"].as_str().unwrap());
        next = p.page.next;
        assert!(whole.len() < 1_000_000);
    }
    assert_eq!(serde_json::from_str::<Value>(&whole).unwrap(), result);
    assert!(output::resolve(&first.tool, &first.args, "wire-fixture")
        .unwrap()
        .is_some());
    // long error metadata is bounded and has its own recovery.
    {
        let message = "\"".repeat(60000);
        let out = wire(
            "run",
            json!({}),
            json!({"set_id":"write-set","result":42,"error":{"kind":"Exception","message":message},"incomplete":true}),
        );
        let v = serde_json::to_value(&out).unwrap();
        assert_eq!(v["set_id"], "write-set");
        assert_eq!(v["result"], 42);
        assert_eq!(v["truncated"], true);
        let mut next = Some(v["error"]["next"].clone());
        let mut full = String::new();
        while let Some(n) = next {
            let Some(output::Resolution::Output(p)) =
                output::resolve("query", &n["args"], "wire-fixture").unwrap()
            else {
                panic!()
            };
            assert!(p.wire_bytes("query") <= 24000);
            let v = serde_json::to_value(p).unwrap();
            full.push_str(v["value"].as_str().unwrap());
            next = v.get("next").cloned();
        }
        assert_eq!(
            serde_json::from_str::<Value>(&full).unwrap()["message"],
            message
        );
    }
}

#[test]
fn draft_wire_reports_the_actual_saved_or_uncertain_write() {
    let tmp = tempfile::tempdir().unwrap();
    let unavailable = stagecoach_mail::MailClient::new(stagecoach_mail::Config {
        imap_host: "imap.example.test".into(),
        secret_file: tmp.path().join("unavailable"),
        ..Default::default()
    });
    for (c, state) in [
        (
            Core::new(
                FakeMail::default(),
                SqliteStore::open(tmp.path().join("saved.db")).unwrap(),
                vec![],
            ),
            "saved",
        ),
        (
            Core::new(
                unavailable,
                SqliteStore::open(tmp.path().join("saving.db")).unwrap(),
                vec![],
            ),
            "saving",
        ),
    ] {
        let x = ctx();
        let c = Arc::new(c);
        let v = call(&c, "draft", draft(), &x).unwrap();
        let row = &v["items"]["items"][0];
        assert_eq!(row["state"], state);
        assert_eq!(v["set_id"], x.set_id);
        let history = call(&c, "changes", json!({"set_id":x.set_id}), &x).unwrap();
        assert!(row["pending_id"].is_string());
        assert_eq!(
            history["items"]["items"][0]["pending_id"],
            row["pending_id"]
        );
        assert_eq!(history["items"]["items"][0]["state"], state);
        let db = rusqlite::Connection::open(tmp.path().join(format!("{state}.db"))).unwrap();
        let id = row["pending_id"].as_str().unwrap();
        let invalid = db
            .execute("UPDATE outbox SET state='exectued' WHERE id=?", [id])
            .unwrap_err();
        assert_eq!(
            invalid.sqlite_error().unwrap().extended_code,
            rusqlite::ffi::SQLITE_CONSTRAINT_CHECK
        );
    }
}

#[test]
fn oversized_identity_in_a_read_cursor_cannot_make_a_continuation_loop() {
    let mut m = message(1);
    m.envelope.key.0 = "k".repeat(18000);
    m.body_text = "b".repeat(20000);
    let key = m.envelope.key.0.clone();
    let c = Arc::new(Core::new(
        FakeMail::new([m]),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let f = stagecoach_mcp::registry::registry()
        .into_iter()
        .find(|f| f.name == "read")
        .unwrap();
    let args = json!({"key":key,"folder":"Inbox"});
    let scope = c.output_scope(&ctx().subject);
    let mut p = f
        .outcome_scoped(
            &args,
            fixture_result(f.name, (f.handler)(&c, args.clone(), &ctx()).unwrap()).unwrap(),
            &scope,
        )
        .unwrap();
    assert!(p.page.next.is_some());
    let mut fragment = String::new();
    let mut body = String::new();
    let mut steps = 0;
    loop {
        assert!(p.wire_bytes("read") <= 48_000);
        let page = serde_json::to_value(&p).unwrap();
        let read = if page["view"] == "fragment" {
            fragment.push_str(page["value"].as_str().unwrap());
            if page["total"].as_u64() == Some(fragment.len() as u64) {
                Some(serde_json::from_str::<Value>(&std::mem::take(&mut fragment)).unwrap())
            } else {
                None
            }
        } else {
            Some(page)
        };
        if let Some(read) = read {
            assert_eq!(read["untrusted_mail"]["headers"]["key"], key);
            body.push_str(
                read["untrusted_mail"]["body_text"]
                    .as_str()
                    .unwrap()
                    .trim_end_matches('…'),
            );
        }
        let Some(n) = p.page.next else {
            break;
        };
        p = match output::resolve(&n.tool, &n.args, &scope).unwrap().unwrap() {
            output::Resolution::Output(p) => p,
            output::Resolution::Arguments(args) => f
                .outcome_scoped(
                    &args,
                    fixture_result(f.name, (f.handler)(&c, args.clone(), &ctx()).unwrap()).unwrap(),
                    &scope,
                )
                .unwrap(),
        };
        steps += 1;
        assert!(steps < 30);
    }
    assert!(fragment.is_empty());
    assert_eq!(body, "b".repeat(20000));
}

/// An oversized pending proposal keeps its actionable shell: ids, kind, state and headers stay
/// on the page, with only the long display field deferred (finding 4, server half).
#[test]
fn oversized_pending_proposal_keeps_its_actionable_shell() {
    let c = Arc::new(Core::new(
        Mail(Arc::new(FakeMail::default())),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    let mut pending = c
        .send(
            json!({"to":"a@example.test","subject":"invitation","body":"x".repeat(60_000)}),
            &x,
        )
        .unwrap();
    pending["kind"] = json!("event");
    pending["operation"] = json!("update");
    let mut before = serde_json::to_value(event()).unwrap();
    before["description"] = json!("short".to_owned());
    let mut proposed = before.clone();
    proposed["description"] = json!("x".repeat(60_000));
    pending["before"] = before.clone();
    pending["proposed"] = proposed.clone();
    let f = stagecoach_mcp::registry::registry()
        .into_iter()
        .find(|f| f.name == "changes")
        .unwrap();
    let scope = c.output_scope(&x.subject);
    let first = serde_json::to_value(
        f.outcome_scoped(
            &json!({"set_id":x.set_id,"pending_id":pending["pending_id"]}),
            fixture_result("changes", json!({"set_id":x.set_id,"changes":[],"calendar":[],"items":[pending],"incomplete":false,"undo_instructions":"Inspect"})).unwrap(),
            &scope,
        )
        .unwrap(),
    )
    .unwrap();
    // The shell is actionable: the card sees exactly which pending row this is and can confirm.
    let rows = first["items"]["items"].as_array().unwrap();
    assert!(
        !rows.is_empty(),
        "no pending shell on the first page: {first}"
    );
    let row = &rows[0];
    assert_eq!(row["kind"], "event");
    assert_eq!(row["state"], "pending");
    assert_eq!(row["confirmation_available"], true);
    assert!(row["pending_id"].is_string() && row["set_id"].is_string());
    assert!(row["subject"].as_str().is_some_and(|s| !s.is_empty()));
    // The long field is the only thing deferred. The continuation re-delivers the complete
    // row — in bounded fragments when the proposal exceeds even the continuation page.
    assert!(
        first["truncated"] == true,
        "the long proposal must say so: {first}"
    );
    let next = first["next"]
        .as_object()
        .expect("continuation for the deferred proposal");
    let mut page = call(&c, next["tool"].as_str().unwrap(), next["args"].clone(), &x).unwrap();
    let row = match page["view"].as_str() {
        Some("row") => page["value"].clone(),
        _ => {
            // The fragments re-deliver the complete row; the chain may then continue into the
            // row's body recovery, so stop as soon as the reassembled text parses as one row.
            let mut text = String::new();
            let mut parsed: Option<Value> = None;
            let mut steps = 0;
            while parsed.is_none() {
                let Some(n) = page.get("next").and_then(Value::as_object).cloned() else {
                    break;
                };
                if n["args"].get("_page").is_none() {
                    break;
                }
                page = call(&c, n["tool"].as_str().unwrap(), n["args"].clone(), &x).unwrap();
                if page["view"] == "row" {
                    parsed = Some(page["value"].clone());
                    break;
                }
                if let Some(piece) = page["value"].as_str() {
                    text.push_str(piece);
                }
                if let Ok(value) = serde_json::from_str::<Value>(&text) {
                    if value["view"] == "row" {
                        parsed = Some(value["value"].clone());
                    }
                }
                steps += 1;
                assert!(steps < 30, "the deferred proposal never terminated");
            }
            let parsed: Value = parsed.unwrap_or_else(|| {
                panic!(
                    "the fragments are not one complete row: {:?}",
                    &text[..text.len().min(160)]
                )
            });
            parsed
        }
    };
    assert_eq!(row["kind"], "event");
    assert!(
        row["before"].is_object() && row["proposed"].is_object(),
        "the deferred row keeps the complete proposal events"
    );
    assert_eq!(
        row["proposed"]["description"].as_str().map(str::len),
        Some(60_000)
    );
    // The authoritative body is recoverable from the row's own continuation.
    let body_next = row["body_next"]
        .as_object()
        .expect("body_next on the deferred row");
    let mut part = call(
        &c,
        body_next["tool"].as_str().unwrap(),
        body_next["args"].clone(),
        &x,
    )
    .unwrap();
    let mut body = part["value"].as_str().unwrap_or_default().to_owned();
    let mut steps = 0;
    while let Some(n) = part.get("next").and_then(Value::as_object).cloned() {
        part = call(&c, n["tool"].as_str().unwrap(), n["args"].clone(), &x).unwrap();
        body.push_str(part["value"].as_str().unwrap_or_default());
        steps += 1;
        assert!(steps < 20, "the body continuation never terminated");
    }
    assert_eq!(body, "x".repeat(60_000));
    // serialized pending events keep complete proposals and operation.
    {
        let mut before = event();
        before.description = Some("old".into());
        let mut proposed = before.clone();
        proposed.description = Some("new".repeat(100));
        let c = Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        );
        let mut raw = c.send(draft(), &ctx()).unwrap();
        raw["kind"] = json!("event");
        raw["operation"] = json!("update");
        raw["before"] = serde_json::to_value(&before).unwrap();
        raw["proposed"] = serde_json::to_value(&proposed).unwrap();
        let out = wire("apply", json!({}), raw);
        let v = serde_json::to_value(out).unwrap();
        let row = &v["items"]["items"][0];
        assert_eq!(row["operation"], "update");
        assert_eq!(row["before"], serde_json::to_value(before).unwrap());
        assert_eq!(row["proposed"], serde_json::to_value(proposed).unwrap());
    }
}

/// A deferred row keeps its clipping and recovery metadata through paging: the last deferred
/// row still reports `truncated` and a next call for its clipped field (finding 5).
#[test]
fn the_last_deferred_row_keeps_clipping_and_recovery_metadata() {
    // ~1000-byte keys push rows past the item budget; a long subject on every message makes
    // each deferred row's display field clip, including the last one delivered.
    let messages: Vec<_> = (0..20)
        .map(|i| {
            let mut m = message(i);
            m.envelope.key.0 = format!("{i:03}") + &"k".repeat(1000);
            m.envelope.subject = "s".repeat(500);
            m
        })
        .collect();
    let c = Arc::new(Core::new(
        FakeMail::new(messages),
        SqliteStore::in_memory().unwrap(),
        vec!["Inbox".into(), "Archive".into()],
    ));
    let x = ctx();
    let keys: Vec<String> = (0..20)
        .map(|i| format!("{i:03}") + &"k".repeat(1000))
        .collect();
    let moved = call(
        &c,
        "act",
        json!({"action":"move","folder":"Inbox","to":"Archive","keys":keys}),
        &x,
    )
    .unwrap();
    assert!(moved["truncated"] == true, "this set must page: {moved}");
    let mut next = moved["next"].as_object().cloned();
    let mut last: Option<Value> = None;
    let mut delivered = 0;
    let mut steps = 0;
    while let Some(n) = next {
        let page = call(&c, n["tool"].as_str().unwrap(), n["args"].clone(), &x).unwrap();
        next = page.get("next").and_then(Value::as_object).cloned();
        // The chain ends with the last deferred rows (packed several to a page); a trailing
        // details fragment is those rows' recovery text, not another row.
        let rows = rows_of(&page);
        if !rows.is_empty() {
            delivered += rows.len();
            assert_eq!(page["shown"].as_u64(), Some(rows.len() as u64));
            last = Some(page);
        }
        steps += 1;
        assert!(steps < 40);
    }
    let last = last.expect("a deferred chain with a last row");
    assert!(
        delivered > 1 && steps < delivered,
        "rows are packed several to a page: {delivered} rows in {steps} pages"
    );
    let rows = rows_of(&last);
    let row = rows.last().unwrap();
    // The final deferred row still reports truncation of its own display field…
    assert!(
        last["truncated"] == true,
        "the last deferred row lost its clipping flag: {last}"
    );
    // …and names how to read the whole field.
    let recovery = last["next"]
        .as_object()
        .expect("recovery call on the last deferred row");
    assert!(
        recovery["tool"].is_string(),
        "the last deferred row must still name its recovery call"
    );
    assert!(row["key"].is_string(), "the row itself is present: {row}");
}

#[test]
fn clipped_open_intent_labels_recover_from_the_original_status_snapshot() {
    use stagecoach_types::{MailKey, MoveIntent, Store};
    for count in [1, 20] {
        let store = SqliteStore::in_memory().unwrap();
        let labels: Vec<_> = (0..count)
            .map(|i| format!("intent {i}: {}", "L".repeat(500)))
            .collect();
        for (i, label) in labels.iter().enumerate() {
            store
                .begin_move(
                    MoveIntent {
                        key: &MailKey(format!("intent-{i}")),
                        from: "Inbox",
                        to: "Archive",
                        via: "mcp",
                        at: 1,
                        set_id: None,
                        label: Some(label),
                    },
                    None,
                )
                .unwrap();
        }
        let core = Arc::new(Core::new(FakeMail::default(), store, vec![]));
        let context = ctx();
        let first = call(&core, "status", json!({}), &context).unwrap();
        assert_eq!(first["truncated"], true);
        assert!(first["open_intents"]["items"][0]["label"]
            .as_str()
            .unwrap()
            .ends_with('…'));
        let mut next = first.get("next").cloned();
        let mut text = String::new();
        let mut deferred = 0;
        let mut steps = 0;
        while let Some(n) = next {
            let page = call(
                &core,
                n["tool"].as_str().unwrap(),
                n["args"].clone(),
                &context,
            )
            .unwrap();
            if page["view"] == "fragment" {
                text.push_str(page["value"].as_str().unwrap());
            }
            let rows = rows_of(&page);
            if !rows.is_empty() {
                deferred += rows.len();
                assert_eq!(page["truncated"], true);
                assert!(
                    page.get("next").is_some(),
                    "clipped deferred row lost its recovery"
                );
            }
            next = page.get("next").cloned();
            steps += 1;
            assert!(steps < 200, "continuation must terminate");
        }
        if count > 1 {
            assert!(deferred > 0, "fixture must exercise deferred rows");
        }
        for label in labels {
            assert!(text.contains(&label), "full original label is recoverable");
        }
    }
}

/// Deferred rows travel together: a continuation page carries as many as fit the item budget,
/// a retry re-delivers exactly that page, and a row larger than the budget still advances alone.
#[test]
fn continuation_pages_pack_rows_to_the_item_budget_and_always_advance() {
    let x = ctx();
    // 300 rows of roughly half a kilobyte each: dozens to a page, never one per call.
    let messages = (0..300).map(|n| {
        let mut m = message(n);
        m.envelope.from_name = format!("{n:03}{}", "n".repeat(300));
        m
    });
    let c = Arc::new(Core::new(
        FakeMail::new(messages),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let first = call(&c, "status", json!({}), &x).unwrap();
    let group = &first["groups"]["pending_classification"];
    assert_eq!(group["total"], 300);
    assert_eq!(group["truncated"], true, "this census must page: {group}");
    let mut keys: Vec<String> = group["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["key"].as_str().unwrap().to_owned())
        .collect();
    let mut next = group["next"].as_object().cloned();
    let (mut pages, mut packed) = (0, 0);
    while let Some(n) = next {
        assert!(
            n["args"].get("_page").is_some(),
            "rows continue through the immutable handle: {n:?}"
        );
        let page = call(&c, n["tool"].as_str().unwrap(), n["args"].clone(), &x).unwrap();
        let rows = rows_of(&page);
        assert!(
            rows.len() >= 2,
            "rows that fit together travel together: {page}"
        );
        assert_eq!(page["view"], "rows");
        assert_eq!(page["shown"].as_u64(), Some(rows.len() as u64));
        // A page's total counts the rows still to deliver, not the whole group.
        assert_eq!(page["total"], 300 - 36);
        let retry = call(&c, n["tool"].as_str().unwrap(), n["args"].clone(), &x).unwrap();
        assert_eq!(
            retry, page,
            "a retry re-delivers the same page, seq included"
        );
        for row in &rows {
            keys.push(row["key"].as_str().unwrap().to_owned());
        }
        packed += rows.len();
        next = page.get("next").and_then(Value::as_object).cloned();
        pages += 1;
        assert!(pages < 20, "the continuation never terminated");
    }
    assert!(
        pages >= 2 && pages < packed,
        "{packed} rows came in {pages} pages"
    );
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), 300, "every row exactly once");
    // A row larger than the item budget is a page of its own, and the rows after it still come.
    let mut huge = message(999);
    huge.envelope.key.0 = "!".repeat(19_900);
    let others = (0..60).map(|n| {
        let mut m = message(n);
        m.envelope.from_name = "n".repeat(300);
        m
    });
    let c = Arc::new(Core::new(
        FakeMail::new(std::iter::once(huge).chain(others)),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let first = call(&c, "status", json!({}), &x).unwrap();
    let group = &first["groups"]["pending_classification"];
    let mut keys: Vec<String> = group["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["key"].as_str().unwrap().to_owned())
        .collect();
    let mut next = group["next"].as_object().cloned();
    let (mut seen_huge, mut pages) = (false, 0);
    while let Some(n) = next {
        let page = call(&c, n["tool"].as_str().unwrap(), n["args"].clone(), &x).unwrap();
        let rows = rows_of(&page);
        assert!(!rows.is_empty(), "a page always advances: {page}");
        if rows[0]["key"]
            .as_str()
            .is_some_and(|k| k.starts_with("!!!"))
        {
            assert_eq!(rows.len(), 1, "an oversized row is alone on its page");
            assert_eq!(page["view"], "row");
            seen_huge = true;
        } else {
            assert!(rows.len() >= 2, "the rows after it travel together: {page}");
        }
        for row in &rows {
            keys.push(row["key"].as_str().unwrap().to_owned());
        }
        next = page.get("next").and_then(Value::as_object).cloned();
        pages += 1;
        assert!(pages < 10);
    }
    assert!(seen_huge, "the oversized row was never delivered");
    assert!(pages >= 2, "the rows after it need a page of their own");
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), 61, "every row exactly once");
}

/// Any field only `status` knows, clipped in a row, names the census snapshot as that row's
/// recovery: the suggestion's reason and the review title, not only the row's own reason.
#[test]
fn every_clipped_status_field_names_the_census_snapshot_as_its_recovery() {
    let envelope = json!({"key":"1@fixture","at":{"folder":"Inbox","id":"1"},"from_name":"Sender","from_addr":"sender@example.test","subject":"Subject","date":"","seen":true,"flagged":false,"has_attachment":false});
    let long = "r".repeat(500);
    let item = |reason: &str, suggestion: Value, review: Value| json!({"envelope": envelope, "reason": reason, "suggestion": suggestion, "review": review});
    let out = wire(
        "status",
        json!({}),
        json!({
            "inbox_total": 2, "needs_you": 2,
            "counts": {"todos": 1, "event_reviews": 1}, "decisions": {"todos": 1, "event_reviews": 1},
            "folders": [], "todo_available": true,
            "todos": [item("Asks you to choose a date", json!({"action":"todo","reason":long}), Value::Null)],
            "event_reviews": [item("Event not confirmed yet: Dentist at 2026-11-18T03:00:00Z", Value::Null,
                json!({"title":long,"start":"2026-11-18T03:00:00Z","reason":"unconfirmed","more":0}))],
            "waiting": [], "unsure": [], "unjudgeable": [], "pending_classification": [],
            "pending": [], "last_run": null, "open_intents": []
        }),
    );
    let v = serde_json::to_value(&out).unwrap();
    assert_eq!(v["truncated"], true, "{v}");
    for (group, field, clipped) in [
        ("todos", "suggestion", "reason"),
        ("event_reviews", "review", "title"),
    ] {
        let row = &v["groups"][group]["items"][0];
        assert!(
            row[field][clipped]
                .as_str()
                .is_some_and(|s| s.ends_with('…')),
            "{field}.{clipped} must be clipped in the row: {row}"
        );
        assert_eq!(row["next"]["tool"], "status", "{row}");
        assert_eq!(
            row["next"]["args"], v["next"]["args"],
            "one shared snapshot"
        );
    }
    // Following it re-delivers the census, which holds both fields whole.
    let mut page = v["next"].as_object().unwrap().clone();
    let mut text = String::new();
    for _ in 0..10 {
        let Some(output::Resolution::Output(p)) = output::resolve(
            page["tool"].as_str().unwrap(),
            &page["args"],
            "wire-fixture",
        )
        .unwrap() else {
            panic!("the snapshot must deliver output")
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["view"], "fragment");
        text.push_str(v["value"].as_str().unwrap());
        match v.get("next").and_then(Value::as_object) {
            Some(n) => page = n.clone(),
            None => break,
        }
    }
    let census: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(census["todos"][0]["suggestion"]["reason"], long);
    assert_eq!(census["event_reviews"][0]["review"]["title"], long);
}

/// Open questions are entities of their own on `status`: clipped like the rows, recovered by
/// the same census snapshot, and paid for out of the same row budget.
#[test]
fn open_questions_are_clipped_recovered_from_the_census_and_share_the_row_budget() {
    let long = "q".repeat(500);
    let question = json!({
        "uid": "matter-1", "title": long, "next_step": long,
        "question": {"id": "q1", "text": "You replied: is this step done?", "answers": ["wait", "keep_open"]},
        "mail": {"key": "1@fixture", "folder": "Inbox", "sender": long, "subject": long}
    });
    let base = json!({
        "inbox_total": 1, "needs_you": 1, "counts": {}, "decisions": {"open_questions": 1},
        "folders": [], "todo_available": false,
        "todos": [], "event_reviews": [], "unsure": [], "unjudgeable": [], "waiting": [], "pending_classification": [],
        "pending": [], "last_run": null, "open_intents": []
    });
    let mut with_question = base.clone();
    with_question["open_questions"] = json!([question.clone()]);
    let out = wire("status", json!({}), with_question);
    let v = serde_json::to_value(&out).unwrap();
    assert_eq!(v["view"], "status", "{v}");
    assert_eq!(v["decisions"]["open_questions"], 1);
    assert_eq!(v["open_questions"].as_array().unwrap().len(), 1);
    let q = &v["open_questions"][0];
    assert_eq!(q["uid"], "matter-1");
    for field in ["title", "next_step"] {
        assert!(
            q[field].as_str().is_some_and(|s| s.ends_with('…')),
            "{field} must be clipped: {q}"
        );
    }
    for field in ["subject", "sender"] {
        assert!(
            q["mail"][field].as_str().is_some_and(|s| s.ends_with('…')),
            "mail.{field} must be clipped: {q}"
        );
    }
    // The question itself is the stored prompt, whole: it is what the person answers.
    assert_eq!(q["question"]["id"], "q1");
    assert_eq!(q["question"]["text"], "You replied: is this step done?");
    assert_eq!(q["question"]["answers"], json!(["wait", "keep_open"]));
    // One shared census snapshot recovers every clipped field of the questions and the rows.
    assert_eq!(q["next"]["tool"], "status", "{q}");
    assert_eq!(v["truncated"], true, "{v}");
    assert_eq!(q["next"]["args"], v["next"]["args"], "one shared snapshot");
    let mut page = v["next"].as_object().unwrap().clone();
    let mut text = String::new();
    for _ in 0..10 {
        let Some(output::Resolution::Output(p)) = output::resolve(
            page["tool"].as_str().unwrap(),
            &page["args"],
            "wire-fixture",
        )
        .unwrap() else {
            panic!("the snapshot must deliver output")
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["view"], "fragment");
        text.push_str(v["value"].as_str().unwrap());
        match v.get("next").and_then(Value::as_object) {
            Some(n) => page = n.clone(),
            None => break,
        }
    }
    let census: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(census["open_questions"][0]["title"], long);
    assert_eq!(census["open_questions"][0]["mail"]["subject"], long);
    // Nothing is clipped, nothing is recovered: the row has no `next` and the page is whole.
    let mut whole = base.clone();
    whole["open_questions"] = json!([{ "uid": "matter-2", "title": "Invoice", "question": {"id": "q2", "text": "Done?", "answers": ["wait"]} }]);
    let v = serde_json::to_value(wire("status", json!({}), whole)).unwrap();
    assert_eq!(v["open_questions"][0]["title"], "Invoice");
    assert!(v["open_questions"][0].get("next").is_none());
    assert_eq!(v["truncated"], false, "{v}");
    // The questions share the row budget: what they take, the mail rows leave, and the whole
    // view still fits its status budget on one page.
    let rows = |n: usize| {
        json!((1..=n).map(|i| json!({
        "envelope": {"key": format!("{i}@fixture"), "at": {"folder": "Inbox", "id": i.to_string()}, "from_name": "Sender", "from_addr": "sender@example.test", "subject": "s".repeat(400), "date": "", "seen": true, "flagged": false, "has_attachment": false},
        "reason": "r".repeat(300)
    })).collect::<Vec<_>>())
    };
    let mut asked = base.clone();
    asked["counts"] = json!({"todos": 60});
    asked["decisions"] = json!({"todos": 60, "open_questions": 10});
    asked["todos"] = rows(60);
    asked["open_questions"] = json!((0..10).map(|i| json!({
        "uid": format!("matter-{i}"), "title": long, "question": {"id": format!("q{i}"), "text": "Done?", "answers": ["wait"]}
    })).collect::<Vec<_>>());
    let with = serde_json::to_value(wire("status", json!({}), asked.clone())).unwrap();
    asked["open_questions"] = json!([]);
    let without = serde_json::to_value(wire("status", json!({}), asked)).unwrap();
    assert_eq!(with["view"], "status", "{}", with["view"]);
    let shown_with = with["groups"]["todos"]["items"].as_array().unwrap().len();
    let shown_without = without["groups"]["todos"]["items"]
        .as_array()
        .unwrap()
        .len();
    assert!(
        shown_with < shown_without,
        "{shown_with} rows beside the questions vs {shown_without} without"
    );
    assert_eq!(with["open_questions"].as_array().unwrap().len(), 10);
    assert_eq!(
        with["groups"]["todos"]["total"], 60,
        "what did not fit continues"
    );
    assert_eq!(with["groups"]["todos"]["next"]["tool"], "status");
}
