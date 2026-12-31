//! What needs the person's decision: one `status` call, the actions that resolve it, and the
//! calls that leave something waiting for confirmation.
use crate::support;
use registry::{SuggestedAction, Suggestion};
use serde_json::json;
use stagecoach_journal::testing::FakeMail;
use stagecoach_mcp::{
    calendar::MailEvent,
    core::{Core, Ctx},
    registry, run,
};
use stagecoach_store::SqliteStore;
use stagecoach_types::mail_event::EventReview;
use stagecoach_types::*;
use std::sync::Arc;
use support::*;

fn mail(id: usize, date: &str) -> Message {
    let mut m = message(id);
    m.envelope.date = date.into();
    m
}
fn judged(kind: Kind, next_step: &str, unread: bool) -> VerdictBody {
    VerdictBody::Judged {
        kind,
        folder: None,
        content_class: "merchant_promotion".into(),
        suggest_delete: false,
        next_step: next_step.into(),
        deadline: None,
        events: vec![],
        attachment_unread: unread,
    }
}
fn verdict(id: usize, body: VerdictBody, score: Option<f32>) -> Verdict {
    Verdict {
        score,
        key: message(id).envelope.key,
        body,
        model: "fixture".into(),
        policy: "fixture".into(),
        at: 0,
    }
}
fn keys(items: &[registry::StatusItem]) -> Vec<String> {
    items.iter().map(|i| i.envelope.key.0.clone()).collect()
}
fn review(id: usize, reason: &str) -> EventReview {
    EventReview {
        key: message(id).envelope.key,
        event_index: 1,
        title: format!("Visit {id}"),
        reason: reason.into(),
        change_kind: EventChangeKind::Reschedule,
        start: "2026-11-20T10:00:00Z".into(),
        end: None,
        has_attendees: false,
        confirmed: true,
        subject: message(id).envelope.subject.clone(),
        sender: message(id).envelope.from_addr.clone(),
        folder: INBOX.into(),
        recorded_at: 5,
    }
}

/// Only what asks something of the person counts as needing them; the Inbox size does not,
/// nor mail that merely arrived or waits on someone else. Rows come newest first.
#[test]
fn status_separates_what_needs_the_person_from_the_inbox_and_lists_newest_first() {
    let mails = [
        mail(1, "2026-11-10T09:00:00Z"),
        // The same instant written with another offset sorts by time, not by its text.
        mail(2, "2026-11-13T23:00:00+11:00"),
        mail(3, "2026-11-13T20:00:00Z"),
        mail(4, "2026-11-15T08:00:00Z"),
        mail(5, "2026-11-15T08:00:00Z"),
        mail(6, "2026-11-09T08:00:00Z"),
        mail(7, "2026-11-16T08:00:00Z"),
        mail(8, "2026-11-17T08:00:00Z"),
        mail(9, "2026-11-18T08:00:00Z"),
        mail(10, "2026-11-19T08:00:00Z"),
    ];
    let store = SqliteStore::in_memory().unwrap();
    for (id, body, score) in [
        (1, judged(Kind::UserAction, "Sign the lease", false), None),
        (2, judged(Kind::UserAction, "Call the school", false), None),
        (3, judged(Kind::UserAction, "Pay the invoice", false), None),
        (
            6,
            judged(Kind::Waiting, "You asked; no answer yet", false),
            None,
        ),
        (7, judged(Kind::Reference, "", true), None),
        (8, judged(Kind::Reference, "", false), Some(0.5)),
        (9, judged(Kind::Reference, "", false), Some(0.1)),
    ] {
        store.put_verdict(&verdict(id, body, score)).unwrap();
    }
    let c = Arc::new(
        Core::new(
            Mail(Arc::new(FakeMail::new(mails.clone()))),
            store,
            vec!["Work".into()],
        )
        .with_policy(AutoMove::default(), true)
        .with_calendar(Box::new(calendar()), "UTC".into())
        .with_todo_lists(Some("personal".into()), None, None),
    );
    let owner = ctx();
    let out = c.status(Default::default(), &owner).unwrap();
    assert_eq!(out.inbox_total, 10);
    assert_eq!(out.needs_you, 5);
    assert_eq!(
        out.decisions.clone().into_iter().collect::<Vec<_>>(),
        vec![
            ("event_reviews".to_owned(), 0),
            ("open_questions".to_owned(), 0),
            ("pending_confirmations".to_owned(), 0),
            ("todos".to_owned(), 3),
            ("unjudgeable".to_owned(), 0),
            ("unsure".to_owned(), 2),
        ]
    );
    assert_eq!(
        out.counts.clone().into_iter().collect::<Vec<_>>(),
        vec![
            ("event_reviews".to_owned(), 0),
            ("open_intents".to_owned(), 0),
            ("pending_classification".to_owned(), 3),
            ("todos".to_owned(), 3),
            ("unjudgeable".to_owned(), 0),
            ("unsure".to_owned(), 2),
            ("waiting".to_owned(), 1),
        ]
    );
    // Newest first by the date the sender wrote; equal instants by key.
    assert_eq!(keys(&out.todos), ["3@fixture", "2@fixture", "1@fixture"]);
    assert_eq!(
        keys(&out.pending_classification),
        ["10@fixture", "4@fixture", "5@fixture"]
    );
    assert_eq!(keys(&out.unsure), ["8@fixture", "7@fixture"]);
    assert_eq!(keys(&out.waiting), ["6@fixture"]);
    // A settled promotion is filed by sync and is not a decision.
    assert!(out.event_reviews.is_empty() && out.unjudgeable.is_empty());
    // The verdict's recommendation rides with the row: a to-do for the person's own step,
    // Archive for a promotion the second opinion is unsure about, nothing where an
    // attachment could not be read.
    let suggestions: Vec<_> = out.todos.iter().map(|i| i.suggestion.clone()).collect();
    assert_eq!(
        suggestions[0],
        Some(Suggestion {
            action: SuggestedAction::Todo,
            folder: None,
            reason: Some("Pay the invoice".into()),
        })
    );
    assert_eq!(
        out.unsure[0].suggestion,
        Some(Suggestion {
            action: SuggestedAction::Archive,
            folder: None,
            reason: None,
        })
    );
    assert!(out.unsure[1].suggestion.is_none());
    // Where mail cannot become a to-do, the person's own step is still not a filing suggestion.
    let bare = Arc::new(
        Core::new(
            Mail(Arc::new(FakeMail::new(mails.clone()))),
            SqliteStore::in_memory().unwrap(),
            vec!["Work".into()],
        )
        .with_policy(AutoMove::default(), true),
    );
    let plain = bare.status(Default::default(), &owner).unwrap();
    assert!(plain.todos.iter().all(|i| i.suggestion.is_none()));
    // The card sees the same numbers and rows.
    let v = serde_json::to_value(support::render("status", &json!({}), out).unwrap()).unwrap();
    assert_eq!(v["inbox_total"], 10);
    assert_eq!(v["needs_you"], 5);
    assert_eq!(v["decisions"]["todos"], 3);
    assert_eq!(v["decisions"]["unsure"], 2);
    assert!(v["decisions"].get("waiting").is_none());
    assert_eq!(v["counts"]["waiting"], 1);
    assert_eq!(v["counts"]["pending_classification"], 3);
    let todos = v["groups"]["todos"]["items"].as_array().unwrap();
    assert_eq!(
        todos
            .iter()
            .map(|r| r["key"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["3@fixture", "2@fixture", "1@fixture"]
    );
    assert_eq!(todos[0]["suggestion"]["action"], "todo");
    assert_eq!(todos[0]["suggestion"]["reason"], "Pay the invoice");
    assert_eq!(
        v["groups"]["unsure"]["items"][0]["suggestion"]["action"],
        "archive"
    );
    assert!(v["groups"]["unsure"]["items"][1]
        .get("suggestion")
        .is_none());
    assert!(v["pending"].is_array() && v["pending"].as_array().unwrap().is_empty());
}

#[test]
fn status_lists_event_reviews_and_counts_what_else_waits() {
    let store = SqliteStore::in_memory().unwrap();
    store
        .put_verdict(&verdict(1, judged(Kind::Reference, "", false), None))
        .unwrap();
    store
        .put_verdict(&verdict(
            2,
            judged(Kind::UserAction, "Bring the keys", false),
            None,
        ))
        .unwrap();
    // Mail 3 is not in Inbox any more: status does not list it, and only sync forgets it.
    stagecoach_store::save_event_reviews(
        &store,
        &[
            review(1, "reschedule"),
            review(2, "attendees"),
            review(3, "cancellation"),
        ],
    )
    .unwrap();
    // An open matter question is a decision too.
    let record: matter::Record = serde_json::from_value(json!({
        "matter": {"uid":"invoice-7","title":"Invoice","kind":"user_action","state":"open","keys":[],"mails":[]},
        "calendar": "Tasks", "mem_pointer": null,
        // The store rebuilds the title from the cached to-do, and the next step from its description.
        "cache": {"todo": {"id":"invoice-7.ics","uid":"invoice-7","recurring":false,"component":"todo","sequence":0,"calendar":"Tasks",
                           "title":"Invoice","attendees":[],"busy":false,"description":"Pay it"},
                  "mails": [], "outcomes": []},
        "question": {"kind":"turn_change","id":"q1","text":"You replied: is this step done?","answers":["wait","keep_open"]}
    }))
    .unwrap();
    store.save_matter(&record).unwrap();
    let c = Core::new(
        Mail(Arc::new(FakeMail::new([message(1), message(2)]))),
        store,
        vec![],
    )
    .with_calendar(Box::new(calendar()), "UTC".into())
    .with_todo_lists(Some("personal".into()), None, None);
    let owner = ctx();
    let out = c.status(Default::default(), &owner).unwrap();
    assert_eq!(keys(&out.event_reviews), ["1@fixture", "2@fixture"]);
    assert_eq!(
        out.event_reviews[0].reason,
        "Rescheduled event: Visit 1 at 2026-11-20T10:00:00Z"
    );
    assert_eq!(
        out.event_reviews[0].review,
        Some(registry::ReviewRef {
            title: "Visit 1".into(),
            start: "2026-11-20T10:00:00Z".into(),
            end: None,
            reason: "reschedule".into(),
            more: 0,
        })
    );
    // A mail with a pending review is never suggested for filing; its own to-do still is.
    assert!(out.event_reviews[0].suggestion.is_none());
    assert_eq!(
        out.event_reviews[1].suggestion,
        Some(Suggestion {
            action: SuggestedAction::Todo,
            folder: None,
            reason: Some("Bring the keys".into()),
        })
    );
    // The review comes first: the mail is in that group, not in to-dos or promotions.
    assert!(out.todos.is_empty() && out.unsure.is_empty());
    assert_eq!(out.decisions["event_reviews"], 2);
    assert_eq!(out.decisions["open_questions"], 1);
    assert_eq!(out.needs_you, 3);
    // The question itself is on `status`, with what answers it and the mail it is about.
    assert_eq!(
        out.open_questions,
        vec![registry::StatusQuestion {
            uid: "invoice-7".into(),
            title: "Invoice".into(),
            next_step: Some("Pay it".into()),
            question: stagecoach_types::matter::Question {
                id: "q1".into(),
                text: "You replied: is this step done?".into(),
                answers: vec![
                    stagecoach_types::matter::Answer::Wait,
                    stagecoach_types::matter::Answer::KeepOpen,
                ],
            },
            mail: None,
        }]
    );
    // A prepared send waits for this person; another subject's is not their decision.
    let pending = c.send(draft(), &owner).unwrap();
    let id = pending["pending_id"].as_str().unwrap();
    let out = c.status(Default::default(), &owner).unwrap();
    assert_eq!(out.decisions["pending_confirmations"], 1);
    assert_eq!(out.needs_you, 4);
    assert_eq!(out.pending.len(), 1);
    assert_eq!(out.pending[0].pending_id, id);
    assert_eq!(out.pending[0].set_id, owner.set_id);
    let stranger = c
        .status(Default::default(), &Ctx::new("someone-else"))
        .unwrap();
    assert_eq!(stranger.decisions["pending_confirmations"], 0);
    assert_eq!(stranger.needs_you, 3);
    // The card and the model both get a way in: the review call for what waits.
    let shown = support::render("status", &json!({}), out).unwrap();
    let v = serde_json::to_value(&shown).unwrap();
    assert_eq!(v["pending"][0]["pending_id"], id);
    let row = &v["groups"]["event_reviews"]["items"][0];
    assert_eq!(row["review"]["reason"], "reschedule");
    assert_eq!(row["review"]["title"], "Visit 1");
    assert_eq!(
        v["groups"]["event_reviews"]["items"][1]["suggestion"]["action"],
        "todo"
    );
    // The card carries the question as its own entity, beside the exact count.
    assert_eq!(v["decisions"]["open_questions"], 1);
    assert_eq!(v["open_questions"][0]["uid"], "invoice-7");
    assert_eq!(v["open_questions"][0]["title"], "Invoice");
    assert_eq!(v["open_questions"][0]["question"]["id"], "q1");
    assert_eq!(
        v["open_questions"][0]["question"]["answers"],
        json!(["wait", "keep_open"])
    );
    assert!(v["open_questions"][0].get("mail").is_none());
    assert_eq!(v["open_questions"][0]["next_step"], "Pay it");
    let text = shown.content("status");
    assert!(text.contains("4 need you"), "{text}");
    assert!(
        text.contains(&format!(
            "changes({{set_id:\"{}\",pending_id:\"{id}\"}})",
            owner.set_id
        )),
        "{text}"
    );
}

#[test]
fn group_and_limit_narrow_the_rows_and_never_the_counts() {
    let store = SqliteStore::in_memory().unwrap();
    for id in 1..=4 {
        store
            .put_verdict(&verdict(id, judged(Kind::UserAction, "Step", false), None))
            .unwrap();
    }
    store
        .put_verdict(&verdict(5, judged(Kind::Waiting, "Waiting", false), None))
        .unwrap();
    let c = Arc::new(Core::new(
        Mail(Arc::new(FakeMail::new(
            (1..=5).map(|id| mail(id, "2026-11-15T08:00:00Z")),
        ))),
        store,
        vec![],
    ));
    let all = c.status(Default::default(), &ctx()).unwrap();
    assert_eq!(all.todos.len(), 4);
    let one = c
        .status(
            registry::StatusInput {
                group: Some("todos".into()),
                limit: Some(1),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(one.todos.len(), 1);
    assert!(one.waiting.is_empty());
    assert_eq!(one.counts["todos"], 4);
    assert_eq!(one.counts["waiting"], 1);
    assert_eq!(one.needs_you, all.needs_you);
    assert_eq!(one.decisions, all.decisions);
    assert_eq!(one.inbox_total, all.inbox_total);
    // The limited group points at its whole listing; a group left out points at its own.
    let shown = support::render("status", &json!({"group":"todos","limit":1}), one).unwrap();
    let v = serde_json::to_value(&shown).unwrap();
    assert_eq!(v["groups"]["todos"]["shown"], 1);
    assert_eq!(
        v["groups"]["todos"]["next"],
        json!({"tool":"status","args":{"group":"todos"}})
    );
    assert_eq!(
        v["groups"]["waiting"]["next"],
        json!({"tool":"status","args":{"group":"waiting"}})
    );
    // A count-only call lists nothing and changes nothing.
    let counted = c
        .status(
            registry::StatusInput {
                group: None,
                limit: Some(0),
            },
            &ctx(),
        )
        .unwrap();
    assert!(counted.todos.is_empty() && counted.waiting.is_empty());
    assert_eq!(counted.needs_you, all.needs_you);
    assert_eq!(counted.decisions, all.decisions);
    // A group nobody knows is refused, and `{}` stays valid.
    assert!(matches!(
        c.status(
            registry::StatusInput {
                group: Some("bogus".into()),
                limit: None
            },
            &ctx()
        ),
        Err(registry::FunctionError::InvalidArguments)
    ));
    // Following the call lists the whole group.
    let rest = call(&c, "status", json!({"group":"todos"}), &ctx()).unwrap();
    assert_eq!(rest["groups"]["todos"]["total"], 4);
    assert_eq!(
        rest["groups"]["todos"]["items"].as_array().unwrap().len(),
        4
    );
}

/// Every group full at once, confirmations waiting and an open intent: still one typed view
/// inside the wire budget, with progress in every group.
#[test]
fn a_full_status_is_one_typed_view_inside_its_wire_budget() {
    // Longer than the display budget (360 bytes), so every long field is clipped with a recovery.
    let long = "x".repeat(400);
    let mails: Vec<_> = (0..60).map(|id| mail(id, "2026-11-15T08:00:00Z")).collect();
    let store = SqliteStore::in_memory().unwrap();
    for id in 0..60 {
        let body = match id % 6 {
            0 => judged(Kind::UserAction, &long, false),
            1 => judged(Kind::Waiting, &long, false),
            2 => VerdictBody::Unjudgeable {
                error: long.clone(),
                fail_count: 1,
                retry_after: 1,
            },
            3 => judged(Kind::Reference, &long, true),
            4 => continue,
            _ => judged(Kind::Reference, "", false),
        };
        store.put_verdict(&verdict(id, body, None)).unwrap();
    }
    let reviews: Vec<_> = (0..60)
        .step_by(6)
        .map(|id| review(id + 5, "unconfirmed"))
        .collect();
    assert_eq!(reviews.len(), 10);
    stagecoach_store::save_event_reviews(&store, &reviews).unwrap();
    let intent = stagecoach_types::MoveIntent {
        key: &message(99).envelope.key,
        from: "Inbox",
        to: "Archive",
        via: "sync",
        at: 1,
        set_id: None,
        label: Some(&long),
    };
    store.begin_move(intent, None).unwrap();
    let c = Arc::new(Core::new(
        Mail(Arc::new(FakeMail::new(mails))),
        store,
        vec![],
    ));
    let owner = ctx();
    for _ in 0..5 {
        c.send(draft(), &owner).unwrap();
    }
    let out = c.status(Default::default(), &owner).unwrap();
    assert_eq!(out.needs_you, 45);
    assert_eq!(out.decisions["pending_confirmations"], 5);
    assert_eq!(out.pending.len(), 5);
    let shown = support::render("status", &json!({}), out).unwrap();
    assert!(matches!(
        shown.view,
        stagecoach_mcp::output::View::Status { .. }
    ));
    assert!(shown.wire_bytes("status") <= 36_000);
    assert!(serde_json::to_value(&shown).unwrap().to_string().len() < 36_000);
    let v = serde_json::to_value(&shown).unwrap();
    for (group, count) in [
        ("todos", 10),
        ("event_reviews", 10),
        ("unsure", 10),
        ("unjudgeable", 10),
        ("waiting", 10),
        ("pending_classification", 10),
    ] {
        let page = &v["groups"][group];
        assert_eq!(page["total"], count, "{group}");
        assert!(
            !page["items"].as_array().unwrap().is_empty(),
            "no progress in {group}"
        );
    }
    // The intent label is clipped with a recovery, and the rows page on.
    assert_eq!(
        v["open_intents"]["items"][0]["label"]
            .as_str()
            .unwrap()
            .chars()
            .last(),
        Some('…')
    );
    assert_eq!(v["truncated"], true);
    assert!(shown.content("status").contains("45 need you"));
}

#[test]
fn trash_is_a_move_with_the_same_undo_and_flagged_mail_goes_when_a_person_asks() {
    let mut flagged = message(2);
    flagged.envelope.flagged = true;
    let mail = Arc::new(FakeMail::new([message(1), flagged]));
    let c = Arc::new(Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let x = ctx();
    let args = json!({"action":"trash","keys":["1@fixture","2@fixture"],"folder":"Inbox"});
    let f = registry::registry()
        .into_iter()
        .find(|f| f.name == "act")
        .unwrap();
    let raw = (f.handler)(&c, args.clone(), &x).unwrap();
    let shown = f.outcome_scoped(&args, raw, "").unwrap();
    // Flagged mail stays in Inbox for automation only; a person's explicit request by key
    // moves it like any other mail.
    assert!(shown.ok, "{:?}", shown.content("act"));
    let v = serde_json::to_value(&shown).unwrap();
    let row = |key: &str| {
        v["changes"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["key"] == key)
            .unwrap()
            .clone()
    };
    assert_eq!(row("1@fixture")["state"], "executed");
    assert_eq!(row("1@fixture")["to"], "Trash");
    assert_eq!(row("2@fixture")["state"], "executed");
    assert_eq!(row("2@fixture")["outcome"], "done");
    assert!(mail
        .find(TRASH, &message(1).envelope.key)
        .unwrap()
        .is_some());
    assert!(mail
        .find(TRASH, &message(2).envelope.key)
        .unwrap()
        .is_some());
    // Undone like any move: both mails are back in Inbox, flagged one included.
    let undone = call(&c, "act", json!({"action":"undo","set_id":v["set_id"]}), &x).unwrap();
    assert_eq!(undone["incomplete"], false);
    assert!(mail
        .find(INBOX, &message(1).envelope.key)
        .unwrap()
        .is_some());
    assert!(mail
        .find(INBOX, &message(2).envelope.key)
        .unwrap()
        .is_some());
    assert!(mail
        .find(TRASH, &message(1).envelope.key)
        .unwrap()
        .is_none());
    // The same argument rules as archive and move.
    assert!(matches!(
        (f.handler)(&c, json!({"action":"trash","keys":[],"folder":"Inbox"}), &x),
        Err(registry::FunctionError::InvalidArguments)
    ));
    assert!(matches!(
        (f.handler)(
            &c,
            json!({"action":"trash","keys":["1@fixture"],"folder":" "}),
            &x
        ),
        Err(registry::FunctionError::InvalidArguments)
    ));
    assert!(matches!(
        (f.handler)(
            &c,
            json!({"action":"trash","keys":["1@fixture"],"folder":"Inbox","to":"Archive"}),
            &x
        ),
        Err(registry::FunctionError::InvalidArguments)
    ));
}

/// A review is answered by dealing with its mail: filed (archived or trashed), or its event
/// created. A refused move answers nothing.
#[test]
fn filing_a_mail_or_creating_its_event_resolves_its_review() {
    let mut flagged = message(4);
    flagged.envelope.flagged = true;
    let store = SqliteStore::in_memory().unwrap();
    stagecoach_store::save_event_reviews(
        &store,
        &[
            review(1, "unconfirmed"),
            review(2, "attendees"),
            review(3, "cancellation"),
            review(4, "reschedule"),
        ],
    )
    .unwrap();
    let c = Core::new(
        Mail(Arc::new(FakeMail::new([
            message(1),
            message(2),
            message(3),
            flagged,
        ]))),
        store,
        vec![],
    )
    .with_calendar(Box::new(calendar()), "UTC".into())
    .with_event_calendar(Some("personal".into()));
    let x = ctx();
    let reviews = || {
        c.status(Default::default(), &x)
            .unwrap()
            .event_reviews
            .iter()
            .map(|i| i.envelope.key.0.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        reviews(),
        ["1@fixture", "2@fixture", "3@fixture", "4@fixture"]
    );
    c.act(
        registry::ActInput::Archive {
            keys: vec!["1@fixture".into()],
            folder: "Inbox".into(),
        },
        &x,
    )
    .unwrap();
    assert_eq!(reviews(), ["2@fixture", "3@fixture", "4@fixture"]);
    c.act(
        registry::ActInput::Trash {
            keys: vec!["2@fixture".into()],
            folder: "Inbox".into(),
        },
        &x,
    )
    .unwrap();
    assert_eq!(reviews(), ["3@fixture", "4@fixture"]);
    c.act(
        registry::ActInput::Event(MailEvent {
            key: "3@fixture".into(),
            folder: "Inbox".into(),
            title: Some("Visit".into()),
            start: "2026-12-11T10:00:00Z".into(),
            end: Some("2026-12-11T10:30:00Z".into()),
            location: None,
            description: None,
        }),
        &x,
    )
    .unwrap();
    assert_eq!(reviews(), ["4@fixture"]);
    // Filing the flagged mail on request resolves its question too: the person dealt
    // with it by filing it.
    c.act(
        registry::ActInput::Archive {
            keys: vec!["4@fixture".into()],
            folder: "Inbox".into(),
        },
        &x,
    )
    .unwrap();
    assert_eq!(reviews(), Vec::<String>::new());
    let events = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Events(
            serde_json::from_value(json!({"calendar":"personal","from":"2026-12-11T00:00:00Z","to":"2026-12-12T00:00:00Z"})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    assert_eq!(
        events["events"][0]["uid"],
        "stagecoach-mail-event-3@fixture"
    );
}

/// Whatever a write leaves waiting for the person is one call away, in the text and as a
/// ready call: for `act`, `send` and `run` alike.
#[test]
fn a_call_that_leaves_something_waiting_names_the_call_that_reviews_it() {
    let c = Arc::new(
        Core::new(
            Mail(Arc::new(FakeMail::default())),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(calendar()), "UTC".into()),
    );
    // A to-do with an attendee on the calendar: created behind a confirmation of its own.
    let owner = ctx();
    let prepared = c
        .calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(json!({"event": {
                "id": "", "uid": "task", "recurring": false, "sequence": 0,
                "calendar": "personal", "title": "Pay the invoice",
                "start": null, "end": null, "due": null, "completed": null, "priority": 3,
                "attendees": [{"address":"mailto:alex@example.test","status":null}], "busy": false,
                "component": "todo"
            }}))
            .unwrap()
            .into(),
            &owner,
        )
        .unwrap();
    let stagecoach_mcp::calendar::CalendarWriteOutput::Pending(p) = prepared else {
        panic!("an attendee write waits for confirmation");
    };
    let token = c.confirmation_preview("owner", &p.pending_id).unwrap().1;
    c.apply(
        json!({"pending_id":p.pending_id,"card_token":token,"action":"confirm"}),
        &owner,
    )
    .unwrap();
    let items = c
        .calendar_read(stagecoach_mcp::calendar::ReadRequest::Items(
            serde_json::from_value(json!({"calendar":"personal"})).unwrap(),
        ))
        .unwrap()
        .into_value()
        .unwrap();
    let todo = &items["items"][0];
    // Completing that to-do involves the attendee again: it waits for the person.
    let x = ctx();
    let args = json!({"action":"complete_todo","calendar":"personal","id":todo["id"],"expected_revision":todo["revision"]});
    let f = registry::registry()
        .into_iter()
        .find(|f| f.name == "act")
        .unwrap();
    let shown = f
        .outcome_scoped(&args, (f.handler)(&c, args.clone(), &x).unwrap(), "")
        .unwrap();
    let v = serde_json::to_value(&shown).unwrap();
    let row = &v["items"]["items"][0];
    assert_eq!(row["state"], "pending");
    assert_eq!(row["kind"], "event");
    assert_eq!(row["operation"], "update");
    assert_eq!(
        v["pending_next"],
        json!({"tool":"changes","args":{"set_id":x.set_id,"pending_id":row["pending_id"]}})
    );
    let text = shown.content("act");
    assert!(
        text.contains("1 item waits for the user's confirmation"),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "changes({{set_id:\"{}\",pending_id:{}}})",
            x.set_id, row["pending_id"]
        )),
        "{text}"
    );
    assert!(text.contains("cannot be given here"), "{text}");
    // The review call is valid: it opens exactly that item.
    let opened = call(&c, "changes", v["pending_next"]["args"].clone(), &x).unwrap();
    assert_eq!(opened["items"]["items"][0]["pending_id"], row["pending_id"]);
    assert_eq!(opened["items"]["items"][0]["state"], "pending");
    // A run that prepares a send reports it the same way.
    let y = ctx();
    let r = run::execute(
        c.clone(),
        "await mail.send({to:'a@example.test',subject:'Hello',body:'Exact body'}); return 1;",
        &y,
        false,
    );
    assert_eq!(r.pending.len(), 1);
    let shown = support::render(
        "run",
        &json!({"source":"x"}),
        registry::CallResult::Tool(registry::ToolResult::Run(r)),
    )
    .unwrap();
    let v = serde_json::to_value(&shown).unwrap();
    assert_eq!(v["pending_next"]["tool"], "changes");
    assert_eq!(v["pending_next"]["args"]["set_id"], y.set_id);
    assert!(v["pending_next"]["args"]["pending_id"].is_string());
    let text = shown.content("run");
    assert!(text.contains("waits for the user's confirmation"), "{text}");
    assert!(text.contains("changes("), "{text}");
    // The direct `send` opens on its item and names the review call.
    let z = ctx();
    let sent = call(&c, "send", draft(), &z).unwrap();
    assert_eq!(sent["view"], "changes");
    assert_eq!(sent["items"]["items"][0]["state"], "pending");
    assert_eq!(
        sent["pending_next"]["args"]["pending_id"],
        sent["items"]["items"][0]["pending_id"]
    );
    assert_eq!(sent["pending_next"]["args"]["set_id"], z.set_id);
    // A run that leaves nothing waiting says nothing about it.
    let quiet = run::execute(c.clone(), "return 1;", &ctx(), false);
    assert!(quiet.pending.is_empty());
    let shown = support::render(
        "run",
        &json!({}),
        registry::CallResult::Tool(registry::ToolResult::Run(quiet)),
    )
    .unwrap();
    assert!(serde_json::to_value(&shown)
        .unwrap()
        .get("pending_next")
        .is_none());
}

/// `inline_ok` is decided on the server from the item alone: only a whole, short item with
/// everything the person must see may be confirmed from an inline card.
#[test]
fn inline_ok_only_for_a_whole_short_item_with_what_the_person_must_see() {
    let c = Core::new(
        Mail(Arc::new(FakeMail::default())),
        SqliteStore::in_memory().unwrap(),
        vec![],
    );
    let x = ctx();
    let raw = c.send(draft(), &x).unwrap();
    let event = serde_json::to_value(event()).unwrap();
    let mut with_event = raw.clone();
    with_event["kind"] = json!("event");
    with_event["operation"] = json!("update");
    with_event["before"] = event.clone();
    with_event["proposed"] = event.clone();
    for (name, item, expected) in [
        ("a short reply", raw.clone(), true),
        (
            "2,401 bytes",
            {
                let mut i = raw.clone();
                i["body"] = json!("x".repeat(2401));
                i
            },
            false,
        ),
        (
            "2,400 bytes",
            {
                let mut i = raw.clone();
                i["body"] = json!("x".repeat(2400));
                i
            },
            true,
        ),
        (
            "twenty-five lines",
            {
                let mut i = raw.clone();
                i["body"] = json!("l\n".repeat(24) + "l");
                i
            },
            false,
        ),
        (
            "twenty-four lines",
            {
                let mut i = raw.clone();
                i["body"] = json!("l\n".repeat(23) + "l");
                i
            },
            true,
        ),
        (
            "nine recipients",
            {
                let mut i = raw.clone();
                i["to"] = json!((1..=9)
                    .map(|n| format!("r{n}@example.test"))
                    .collect::<Vec<_>>()
                    .join(", "));
                i
            },
            false,
        ),
        (
            "eight recipients",
            {
                let mut i = raw.clone();
                i["to"] = json!((1..=8)
                    .map(|n| format!("r{n}@example.test"))
                    .collect::<Vec<_>>()
                    .join(", "));
                i
            },
            true,
        ),
        (
            "commas inside addresses",
            {
                let mut i = raw.clone();
                i["to"] = json!("\"Doe, Jane\" <jane@example.test>, <bob@example.test>");
                i
            },
            true,
        ),
        // Longer than the display budget (360 bytes), so the row says it was clipped.
        (
            "a long subject",
            {
                let mut i = raw.clone();
                i["subject"] = json!("s".repeat(400));
                i
            },
            false,
        ),
        (
            "a long recipient line",
            {
                let mut i = raw.clone();
                i["to"] = json!(format!("{} <{}>", "n".repeat(400), "a@example.test"));
                i
            },
            false,
        ),
        ("an event with both snapshots", with_event.clone(), true),
        (
            "an event without its proposal",
            {
                let mut i = with_event.clone();
                i["proposed"] = json!(null);
                i
            },
            false,
        ),
        (
            "a creation with its proposal",
            {
                let mut i = with_event.clone();
                i["operation"] = json!("create");
                i["before"] = json!(null);
                i
            },
            true,
        ),
        (
            "a deletion without its before",
            {
                let mut i = with_event.clone();
                i["operation"] = json!("delete");
                i["before"] = json!(null);
                i
            },
            false,
        ),
        (
            "no longer pending",
            {
                let mut i = raw.clone();
                i["state"] = json!("discarded");
                i
            },
            false,
        ),
    ] {
        let shown = support::render("send", &json!({}), item).unwrap();
        let v = serde_json::to_value(&shown).unwrap();
        // A false verdict is left out rather than spelled out.
        assert_eq!(
            v["items"]["items"][0]["inline_ok"].as_bool(),
            expected.then_some(true),
            "{name}: {}",
            v["items"]["items"][0]
        );
    }
    // A body too long for one page (16,000 bytes) can never be confirmed from what was shown of it.
    let mut long = raw.clone();
    long["body"] = json!("x".repeat(20_000));
    let shown = support::render("send", &json!({}), long).unwrap();
    let v = serde_json::to_value(&shown).unwrap();
    assert!(v["items"]["items"][0].get("inline_ok").is_none());
    assert!(v["items"]["items"][0]["body_next"].is_object());
}

#[test]
fn server_instructions_name_the_one_call_check_in_and_the_draft_or_send_choice() {
    use rmcp::ServerHandler;
    let server = stagecoach_mcp::server::McpServer::new(Arc::new(Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )));
    let said = server.get_info().instructions.unwrap();
    assert!(said.len() <= 1000, "{}", said.len());
    for word in [
        "status",
        "needs_you",
        "draft",
        "send",
        "1 hour",
        "trash",
        "undo",
    ] {
        assert!(said.contains(word), "{word}: {said}");
    }
    assert!(!said.contains("app-only") && !said.contains("Stagecoach inbox"));
}
