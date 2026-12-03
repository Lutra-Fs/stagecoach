//! Lane Z: the server fields the card needs — `seq` on every card result, recent sets in
//! words, folders wherever mail is shown. Each rule is tested on real serialized output
//! through the real handlers; no raw markers are needed (`body_next` already marks a clip).
mod support;
use serde_json::{json, Value};
use stagecoach_journal::testing::FakeMail;
use stagecoach_journal::testing::MoveFault;
use stagecoach_mcp::core::{Core, Ctx};
use stagecoach_mcp::{output, run};
use stagecoach_store::SqliteStore;
use stagecoach_types::calendar::{Attendee, CalendarError};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use support::*;

/// The recent-set row of one set, through the real `changes` handler.
fn set_row(c: &Arc<Core>, x: &Ctx) -> Value {
    let recent = call(c, "changes", json!({}), x).unwrap();
    recent["sets"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["set_id"] == json!(x.set_id))
        .cloned()
        .unwrap_or_else(|| panic!("set {} missing: {recent}", x.set_id))
}

/// Item 2: `seq` rides at the top of `structuredContent` for every card tool, grows strictly,
/// and survives continuations. The card compares it to mark older cards of a kind read-only.
#[test]
fn every_card_result_carries_a_strictly_growing_seq() {
    let mut m = message(1);
    m.body_text = "b".repeat(20_000); // forces a read continuation
    m.envelope.subject = "s".repeat(400); // forces the subject's cached recovery page
    let c = Arc::new(Core::new(
        FakeMail::new([m.clone()]),
        SqliteStore::in_memory().unwrap(),
        vec!["Work".into(), "Receipts".into()],
    ));
    let x = ctx();
    let mut seqs = Vec::new();
    for (tool, args) in [
        ("status", json!({})),
        ("search", json!({"folder":"Inbox","query":""})),
        ("read", json!({"key":"1@fixture","folder":"Inbox"})),
        ("changes", json!({})),
        ("agenda", json!({})),
    ] {
        let _ = tool;
        let v = call(&c, tool, args, &x).unwrap();
        let seq = v["seq"]
            .as_u64()
            .unwrap_or_else(|| panic!("{tool} carries no seq: {v}"));
        assert!(
            seq > 1_700_000_000_000,
            "{tool} seq is not epoch milliseconds: {seq}"
        );
        seqs.push(seq);
    }
    let sorted = {
        let mut s = seqs.clone();
        s.sort_unstable();
        s
    };
    let mut deduped = sorted.clone();
    deduped.dedup();
    assert_eq!(
        sorted, deduped,
        "seq values must be distinct so two results of a kind always order"
    );
    // Continuations carry it too. A cached continuation page (an oversized query return
    // value) keeps the seq it was made with on retry — a retry is the same result, not a newer
    // one — while the pages of one chain still grow past every earlier one.
    let c2 = Arc::new(Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x2 = ctx();
    let page = call(
        &c2,
        "query",
        json!({"source":"return 'x'.repeat(60000);"}),
        &x2,
    )
    .unwrap();
    let next = page["next"]
        .as_object()
        .expect("the return value pages")
        .clone();
    assert!(
        next["args"].get("_page").is_some(),
        "this continuation is a cached page"
    );
    let first = call(
        &c2,
        next["tool"].as_str().unwrap(),
        next["args"].clone(),
        &x2,
    )
    .unwrap();
    let first_seq = first["seq"].as_u64().unwrap();
    assert!(
        first_seq > page["seq"].as_u64().unwrap(),
        "a later page must not look older than its first"
    );
    let retry = call(
        &c2,
        next["tool"].as_str().unwrap(),
        next["args"].clone(),
        &x2,
    )
    .unwrap();
    assert_eq!(
        retry["seq"], first_seq,
        "a retry is the same result, not a newer one"
    );
    let second = call(
        &c2,
        retry["next"]["tool"].as_str().unwrap(),
        retry["next"]["args"].clone(),
        &x2,
    )
    .unwrap();
    assert!(
        second["seq"].as_u64().unwrap() > first_seq,
        "the chain keeps growing"
    );
}

/// Item 2, invariants of the number itself: strictly increasing under a frozen clock is not
/// testable from outside, so pin the property the card relies on — no two results share one.
#[test]
fn seq_never_repeats_across_many_rapid_results() {
    let c = Arc::new(Core::new(
        FakeMail::new((0..3).map(message)),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..50 {
        let v = call(&c, "changes", json!({}), &x).unwrap();
        assert!(
            seen.insert(v["seq"].as_u64().unwrap()),
            "seq repeated within one millisecond"
        );
    }
}

/// Item 3: `changes({})` lists sets as `{set_id, label, at}`. Labels come from the typed set
/// contents in one function, clipped as display text and never the id; `at` is the epoch
/// seconds of the set's last item.
#[test]
fn recent_sets_are_listed_in_words_with_their_last_time() {
    let c = Arc::new(Core::new(
        Mail(Arc::new(FakeMail::new([
            message(1),
            message(2),
            message(3),
        ]))),
        SqliteStore::in_memory().unwrap(),
        vec!["Work".into(), "Archive".into()],
    ));
    // One archived mail with a subject: named, not counted. Each call gets its own set.
    let archive_set = call(
        &c,
        "act",
        json!({"action":"archive","folder":"Inbox","keys":["1@fixture"]}),
        &ctx(),
    )
    .unwrap()["set_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // A batch to one folder: counted with its target.
    let move_set = call(
        &c,
        "act",
        json!({"action":"move","folder":"Inbox","to":"Work","keys":["2@fixture","3@fixture"]}),
        &ctx(),
    )
    .unwrap()["set_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // A saved reply draft.
    let draft_set = call(
        &c,
        "draft",
        json!({"reply_key":"1@fixture","reply_folder":"Archive","body":"Hello"}),
        &ctx(),
    )
    .unwrap()["set_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let x = ctx();

    let recent = call(&c, "changes", json!({}), &x).unwrap();
    let sets = recent["sets"]["items"]
        .as_array()
        .expect("recent sets list");
    let row = |id: &str| {
        sets.iter()
            .find(|s| s["set_id"] == id)
            .unwrap_or_else(|| panic!("set {id} missing: {recent}"))
    };
    // No label is a raw id; every row says what the set is and when its last item landed.
    for s in sets {
        assert!(s["set_id"].is_string(), "the identity stays whole");
        assert!(s["at"].as_i64().is_some(), "at is epoch seconds: {s}");
        if let Some(label) = s["label"].as_str() {
            assert!(
                !label.contains("set_id") && !label.contains('@') || label.contains('“'),
                "label is display text: {label}"
            );
        }
    }
    let labelled = row(&archive_set);
    assert_eq!(
        labelled["label"],
        json!("Subject archived"),
        "one moved mail is named: {labelled}"
    );
    let batch = row(&move_set);
    assert_eq!(
        batch["label"],
        json!("2 mails moved to Work"),
        "a batch is counted with its target: {batch}"
    );
    let reply = row(&draft_set);
    assert_eq!(
        reply["label"],
        json!("Reply “Re: Subject” saved"),
        "a saved reply is named by its subject: {reply}"
    );
    // The recent list is newest first.
    let at: Vec<i64> = sets.iter().map(|s| s["at"].as_i64().unwrap()).collect();
    let mut sorted = at.clone();
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    assert_eq!(at, sorted, "sets are newest first: {recent}");
}

/// Item 3, the undo shape: a reversed set says the mail came back.
#[test]
fn an_undone_set_is_said_in_words() {
    let c = Arc::new(Core::new(
        Mail(Arc::new(FakeMail::new([message(1)]))),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    let archived = call(
        &c,
        "act",
        json!({"action":"archive","folder":"Inbox","keys":["1@fixture"]}),
        &x,
    )
    .unwrap();
    let set = archived["set_id"].as_str().unwrap().to_owned();
    call(&c, "act", json!({"action":"undo","set_id":set}), &x).unwrap();
    let recent = call(&c, "changes", json!({}), &x).unwrap();
    let row = recent["sets"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["set_id"] == set)
        .unwrap();
    assert_eq!(
        row["label"],
        json!("Subject moved back"),
        "the reversal names the mail: {row}"
    );
}

/// Review finding 1: a calendar set's label states the actual outcome. A confirmed create is
/// "added"; a create interrupted after its intent was saved is never "added"; a confirmation
/// the backend refuses is said as refused. All three through the real handlers.
#[test]
fn calendar_set_labels_state_the_actual_outcome() {
    // Applied create: said as done.
    let c = Arc::new(
        Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(calendar()), "UTC".into()),
    );
    let x = ctx();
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
    assert_eq!(set_row(&c, &x)["label"], json!("Event added"));

    // Interrupted after the intent was saved: the outcome is unknown, so the label says so
    // instead of claiming the event was added. The Core is rebuilt as after a restart.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let b = calendar();
        b.panic_after_write.set(true);
        let panicked = Core::new(
            FakeMail::default(),
            SqliteStore::open(&path).unwrap(),
            vec![],
        )
        .with_calendar(Box::new(b), "UTC".into());
        assert!(catch_unwind(AssertUnwindSafe(|| {
            panicked
                .calendar_write(
                    serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(
                        json!({"event":event()}),
                    )
                    .unwrap()
                    .into(),
                    &x,
                )
                .map(stagecoach_mcp::registry::CallResult::Calendar)
        }))
        .is_err());
    }
    let c = Arc::new(
        Core::new(
            FakeMail::default(),
            SqliteStore::open(&path).unwrap(),
            vec![],
        )
        .with_calendar(Box::new(calendar()), "UTC".into()),
    );
    assert_eq!(
        set_row(&c, &x)["label"],
        json!("Event added, outcome unverified")
    );

    // An invitation the backend refuses on confirmation: refused, in words, with its title.
    let b = calendar();
    *b.next_mutation.borrow_mut() = Some(Err(CalendarError::Conflict("fixture conflict".into())));
    let c = Arc::new(
        Core::new(
            FakeMail::default(),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(b), "UTC".into()),
    );
    let x = ctx();
    let mut guest = event();
    guest.title = "Review with Alex".into();
    guest.attendees.push(Attendee {
        address: "mailto:alex@example.test".into(),
        status: None,
    });
    let pending = c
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
    assert_eq!(pending["state"], json!("pending"));
    let id = pending["pending_id"].as_str().unwrap().to_owned();
    let token = c.confirmation_preview("owner", &id).unwrap().1;
    let applied = c
        .apply(
            json!({"pending_id":id,"card_token":token,"action":"confirm"}),
            &x,
        )
        .unwrap();
    assert_eq!(applied["state"], json!("rejected"));
    assert_eq!(set_row(&c, &x)["label"], json!("Review with Alex refused"));
}

/// Review finding 3: a waiting send and a waiting event are named by their own subject and
/// title, read from the stored payload through the module that wrote it — and the words
/// follow the row's outcome once it is discarded or left unverified.
#[test]
fn pending_send_and_event_sets_are_named_by_their_contents() {
    let m = Arc::new(FakeMail::default());
    let c = Arc::new(
        Core::new(Mail(m.clone()), SqliteStore::in_memory().unwrap(), vec![])
            .with_calendar(Box::new(calendar()), "UTC".into()),
    );

    // A send prepared through the real handler: named by its subject while it waits.
    let s = ctx();
    c.send(
        json!({"to":"person@example.test","subject":"Re: Budget","body":"Hi"}),
        &s,
    )
    .unwrap();
    assert_eq!(
        set_row(&c, &s)["label"],
        json!("Reply “Re: Budget” waiting for confirmation")
    );

    // A calendar invitation waiting for confirmation: named by the event's title.
    let e = ctx();
    let mut guest = event();
    guest.title = "Review with Alex".into();
    guest.attendees.push(Attendee {
        address: "mailto:alex@example.test".into(),
        status: None,
    });
    let pending = c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event":guest}))
                .unwrap()
                .into(),
            &e,
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(pending["state"], json!("pending"));
    assert_eq!(
        set_row(&c, &e)["label"],
        json!("Review with Alex waiting for confirmation")
    );

    // A send discarded by the person: the same subject, said as discarded.
    let id = pending["pending_id"].as_str().unwrap();
    let token = c.confirmation_preview("owner", id).unwrap().1;
    c.apply(
        json!({"pending_id":id,"card_token":token,"action":"discard"}),
        &e,
    )
    .unwrap();
    assert_eq!(
        set_row(&c, &e)["label"],
        json!("Review with Alex discarded")
    );

    // A confirmed send whose submission failed: never "waiting" again — sent but unverified.
    m.fail_send();
    let pending = c
        .changes(
            stagecoach_mcp::registry::ChangesInput {
                pending_id: None,
                set_id: Some(s.set_id.clone()),
            },
            &s,
        )
        .unwrap();
    let pending_id = pending["items"][0]["pending_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = c.confirmation_preview("owner", &pending_id).unwrap().1;
    let applied = c
        .apply(
            json!({"pending_id":pending_id,"card_token":token,"action":"confirm"}),
            &s,
        )
        .unwrap();
    assert_eq!(applied["state"], json!("unverified"));
    assert_eq!(
        set_row(&c, &s)["label"],
        json!("Reply “Re: Budget” sent, outcome unverified")
    );
}

/// Review finding 4: a batch moved to different folders in one set is described by what
/// happened — per destination — and never as "archived" when nothing went to Archive.
#[test]
fn a_batch_to_different_folders_is_said_per_destination() {
    let c = Arc::new(Core::new(
        FakeMail::new([message(1), message(2), message(3), message(4)]),
        SqliteStore::in_memory().unwrap(),
        vec!["Work".into(), "Receipts".into(), "Archive".into()],
    ));
    let x = ctx();
    let r = run::execute(
        c.clone(),
        "await mail.act({action:'move',keys:['1@fixture'],folder:'Inbox',to:'Work'}); \
         await mail.act({action:'move',keys:['2@fixture'],folder:'Inbox',to:'Receipts'}); return 1;",
        &x,
        false,
    );
    assert!(r.error.is_none(), "{:?}", serde_json::to_value(&r));
    assert_eq!(
        set_row(&c, &x)["label"],
        json!("2 mails moved: 1 to Receipts, 1 to Work")
    );

    // A mix that includes Archive says the archived share instead of naming the folder.
    let y = ctx();
    let r = run::execute(
        c.clone(),
        "await mail.act({action:'move',keys:['3@fixture'],folder:'Inbox',to:'Archive'}); \
         await mail.act({action:'move',keys:['4@fixture'],folder:'Inbox',to:'Work'}); return 1;",
        &y,
        false,
    );
    assert!(r.error.is_none(), "{:?}", serde_json::to_value(&r));
    assert_eq!(
        set_row(&c, &y)["label"],
        json!("2 mails moved: 1 archived, 1 to Work")
    );
}

/// Review round 2, finding 1: a draft whose save (or deletion) never finished keeps its
/// durable in-progress state; the recent-set label must never claim it was saved (or
/// deleted) when the backend answer never came.
#[test]
fn interrupted_draft_operations_are_not_said_as_done() {
    use stagecoach_types::Store;
    let owner = ctx();
    for (state, verb) in [("saving", "being saved"), ("deleting", "being deleted")] {
        let store = SqliteStore::in_memory().unwrap();
        store
            .insert_outbox(&stagecoach_types::OutboxRecord {
                id: format!("draft-{state}"),
                set_id: format!("set-{state}"),
                subject: owner.subject.clone(),
                kind: stagecoach_types::OutboxKind::Draft,
                state: stagecoach_types::OutboxState::parse(state).unwrap(),
                payload: serde_json::to_string(&json!({"to":"person@example.test","subject":"Hello","body":"Hi","reply_key":null,"reply_folder":null})).unwrap(),
                backend_id: None,
                token_hash: None,
                expires: 0,
                result: None,
                at: chrono::Utc::now().timestamp(),
            })
            .unwrap();
        let c = Arc::new(Core::new(
            Mail(Arc::new(FakeMail::default())),
            store,
            vec![],
        ));
        let recent = call(&c, "changes", json!({}), &owner).unwrap();
        let row = recent["sets"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["set_id"] == json!(format!("set-{state}")))
            .unwrap_or_else(|| panic!("{state} row missing: {recent}"));
        assert_eq!(
            row["label"],
            json!(format!("Reply “Hello” {verb}")),
            "in-progress draft state {state}"
        );
    }
}

/// Review round 2, finding 2: a set left with only uncertain moves (the service died
/// mid-move) still says what it is — which mail, and that the outcome is unverified —
/// instead of losing its label exactly when review is needed.
#[test]
fn uncertain_move_sets_keep_a_label() {
    let mail = FakeMail::new([message(1)]);
    mail.script(MoveFault::ServiceAfter);
    let c = Arc::new(Core::new(
        Mail(Arc::new(mail)),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    let archived = call(
        &c,
        "act",
        json!({"action":"archive","folder":"Inbox","keys":["1@fixture"]}),
        &x,
    )
    .unwrap();
    assert_eq!(
        archived["incomplete"],
        json!(true),
        "the fixture makes the move uncertain"
    );
    assert_eq!(
        set_row(&c, &x)["label"],
        json!("Subject moved, outcome unverified"),
        "an uncertain set keeps its label"
    );
}

/// Review round 2, finding 3: records are not mails. One mail archived and then moved on is
/// one mail that ended up in Work, named once — not two mails.
#[test]
fn move_labels_count_mails_not_records() {
    let c = Arc::new(Core::new(
        FakeMail::new([message(1)]),
        SqliteStore::in_memory().unwrap(),
        vec!["Work".into(), "Archive".into()],
    ));
    let x = ctx();
    let r = run::execute(
        c.clone(),
        "await mail.act({action:'archive',keys:['1@fixture'],folder:'Inbox'}); \
         await mail.act({action:'move',keys:['1@fixture'],folder:'Archive',to:'Work'}); return 1;",
        &x,
        false,
    );
    assert!(r.error.is_none(), "{:?}", serde_json::to_value(&r));
    assert_eq!(
        set_row(&c, &x)["label"],
        json!("Subject moved to Work"),
        "two records over one mail are one mail in its final place"
    );
}

/// Review round 2, finding 4: a clipped set label follows the shared truncation contract —
/// the outcome says `truncated`, names its recovery, and the continuation reads the label
/// whole.
#[test]
fn a_clipped_set_label_is_recoverable_through_the_shared_contract() {
    let mut m = message(1);
    m.envelope.subject = "S".repeat(1_000);
    let mail = FakeMail::new([m]);
    let c = Arc::new(Core::new(
        Mail(Arc::new(mail)),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    call(
        &c,
        "act",
        json!({"action":"archive","folder":"Inbox","keys":["1@fixture"]}),
        &x,
    )
    .unwrap();
    let recent = call(&c, "changes", json!({}), &x).unwrap();
    let row = &recent["sets"]["items"][0];
    assert!(
        row["label"].as_str().unwrap().ends_with('…'),
        "the label is clipped: {row}"
    );
    assert_eq!(
        recent["truncated"],
        json!(true),
        "the outcome admits the clip: {recent}"
    );
    // The continuation named by the outcome reads the whole label: the authoritative
    // snapshot carries the subject uncut.
    let next = recent["next"].as_object().cloned().unwrap();
    let page = call(&c, next["tool"].as_str().unwrap(), next["args"].clone(), &x).unwrap();
    let whole = serde_json::to_string(&page).unwrap();
    assert!(
        whole.contains(&"S".repeat(300)),
        "the whole subject is reachable: {page}"
    );
}

/// Item 4: `read` and `search` carry `folders` exactly as `status` does, from one source —
/// the configured move targets, not the backend's whole mailbox.
#[test]
fn search_and_read_carry_the_configured_folders_as_status_does() {
    let c = Arc::new(Core::new(
        Mail(Arc::new(FakeMail::new([message(1)]))),
        SqliteStore::in_memory().unwrap(),
        vec!["Work".into(), "Receipts".into(), "Travel".into()],
    ));
    let x = ctx();
    let status = call(&c, "status", json!({}), &x).unwrap();
    let expected = json!(["Work", "Receipts", "Travel"]);
    assert_eq!(
        status["folders"], expected,
        "status reports the configured move targets"
    );
    let search = call(&c, "search", json!({"folder":"Inbox","query":""}), &x).unwrap();
    assert_eq!(
        search["folders"], expected,
        "search carries the same folders: {search}"
    );
    let read = call(&c, "read", json!({"key":"1@fixture","folder":"Inbox"}), &x).unwrap();
    assert_eq!(
        read["folders"], expected,
        "read carries the same folders: {read}"
    );
    // The source is the configuration, not the backend listing: the standard folders a person
    // never files into appear only if the operator actually configured them.
    for v in [&status, &search, &read] {
        let folders = v["folders"].as_array().unwrap();
        assert!(
            !folders.iter().any(|f| f == "Inbox" || f == "Trash"),
            "standard folders are never move targets: {folders:?}"
        );
    }
}

/// Item 5: a clipped pending body needs no separate `body_truncated` flag — `body_next`
/// already marks it, and the serialized output carries no such field anywhere.
#[test]
fn pending_rows_mark_a_clipped_body_with_body_next_only() {
    let c = Arc::new(Core::new(
        Mail(Arc::new(FakeMail::default())),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    let long = call(
        &c,
        "draft",
        json!({"to":"person@example.test","subject":"Hello","body":"B".repeat(10_000)}),
        &x,
    )
    .unwrap();
    let row = &long["items"]["items"][0];
    assert!(
        row["body"].as_str().unwrap().ends_with('…'),
        "the shown body is clipped: {row}"
    );
    assert!(
        row["body_next"].is_object(),
        "body_next marks the clip and names the recovery call: {row}"
    );
    assert!(
        row.get("body_truncated").is_none(),
        "no separate raw marker exists"
    );
    // The row carries no flag of its own: the page-level `truncated` is the shared output
    // marker at the outcome level, never a property of the body.
    // And the whole body is recoverable through the call `body_next` names.
    let next = row["body_next"].as_object().unwrap();
    let mut page = call(&c, next["tool"].as_str().unwrap(), next["args"].clone(), &x).unwrap();
    let mut body = page["value"].as_str().unwrap_or_default().to_owned();
    let mut steps = 0;
    while let Some(n) = page.get("next").and_then(Value::as_object).cloned() {
        page = call(&c, n["tool"].as_str().unwrap(), n["args"].clone(), &x).unwrap();
        body.push_str(page["value"].as_str().unwrap_or_default());
        steps += 1;
        assert!(steps < 10);
    }
    assert_eq!(body, "B".repeat(10_000));
    // No leftover flag or comment claims otherwise anywhere in the crate.
    let sources = [
        "src/output.rs",
        "src/output/changes.rs",
        "src/output/mail.rs",
        "src/registry.rs",
        "src/confirmation.rs",
    ];
    for path in sources {
        let text = std::fs::read_to_string(path).unwrap_or_else(|_| panic!("{path}"));
        assert!(
            !text.contains("body_truncated"),
            "{path} still mentions a separate flag"
        );
    }
}

/// Item 2 again, at the wire edge: the seq is part of the typed output, so the advertised
/// schemas include it (schema and output cannot drift).
#[test]
fn seq_is_part_of_the_typed_output_schema() {
    let tools = stagecoach_mcp::registry::registry();
    for name in ["status", "search", "read", "agenda", "changes"] {
        let f = tools.iter().find(|f| f.name == name).unwrap();
        let t = serde_json::to_value(f.tool()).unwrap();
        let properties = t["outputSchema"]["properties"]
            .as_object()
            .expect("outcome schema");
        assert!(
            properties.contains_key("seq"),
            "{name} output schema lacks seq"
        );
    }
    // A continuation's fragment shape carries it too (the shared Outcome).
    let c = Arc::new(Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    let v = call(
        &c,
        "query",
        json!({"source":"return 'x'.repeat(40000);"}),
        &x,
    )
    .unwrap();
    assert!(
        v["seq"].as_u64().is_some(),
        "the code view stamps seq on its first page: {v}"
    );
    let next = v["next"]
        .as_object()
        .cloned()
        .expect("a fragment continuation");
    let page = call(&c, next["tool"].as_str().unwrap(), next["args"].clone(), &x).unwrap();
    assert!(
        page["seq"].as_u64().is_some(),
        "fragments carry seq: {page}"
    );
    let _ = output::check;
}

/// Review round 3: a set whose every move was refused (a flagged mail stays in Inbox) still
/// says which mail and that it was not moved.
#[test]
fn refused_move_sets_keep_a_label() {
    let mut flagged = message(1);
    flagged.envelope.flagged = true;
    let c = Arc::new(Core::new(
        FakeMail::new([flagged]),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    let r = call(
        &c,
        "act",
        json!({"action":"archive","folder":"Inbox","keys":["1@fixture"]}),
        &x,
    )
    .unwrap();
    assert_eq!(r["changes"]["items"][0]["state"], json!("rejected"), "{r}");
    assert_eq!(set_row(&c, &x)["label"], json!("Subject not moved"));
}
