use serde_json::json;
use stagecoach_calendula::testing::FakeCalendar;
use stagecoach_journal::calendar::{execute_in_set, Write};
use stagecoach_journal::testing::FakeMail;
use stagecoach_matters::{
    briefing,
    live::{IntakeOutcome, Session, DELETED, REPLIED},
    State,
};
use stagecoach_store::SqliteStore;
use stagecoach_types::{calendar::*, matter::Answer, *};

fn calendar() -> FakeCalendar {
    FakeCalendar::new(
        ["action", "waiting"]
            .map(|id| Calendar {
                id: id.into(),
                name: id.into(),
                components: None,
                timezone: None,
            })
            .to_vec(),
        vec![],
    )
}
fn fixture(key: &str, parent: Option<&str>) -> Message {
    serde_json::from_value(json!({"envelope":{"key":key,"at":{"id":key,"folder":"Inbox"},"from_name":"Ann","from_addr":"ann@example.test","subject":"Invoice","date":"2026-11-25T10:00:00Z","seen":true,"flagged":false,"has_attachment":false},"in_reply_to":parent.into_iter().collect::<Vec<_>>(),"body_text":"","attachments":[]})).unwrap()
}
fn intake(run: &mut Session, m: &Message, kind: Kind) -> bool {
    let v = verdict(m, kind);
    run.intake(
        m,
        &v,
        "2026-11-25".parse().unwrap(),
        &["owner@example.test".into()],
    )
    .unwrap()
        == IntakeOutcome::Applied
}
fn verdict(m: &Message, kind: Kind) -> Verdict {
    Verdict {
        key: m.envelope.key.clone(),
        body: VerdictBody::Judged {
            kind,
            folder: None,
            content_class: "action".into(),
            suggest_delete: false,
            next_step: "Pay invoice".into(),
            deadline: Some("2026-11-26".into()),
            events: vec![],
            attachment_unread: false,
        },
        at: 0,
        model: "fixture".into(),
        policy: "fixture".into(),
        score: None,
    }
}
fn session<'a>(b: &'a FakeCalendar, s: &'a SqliteStore, set: &'a str, dry: bool) -> Session<'a> {
    Session::open(
        b,
        s,
        stagecoach_matters::live::ListScope {
            action: "action",
            waiting: "waiting",
            groups: &Default::default(),
        },
        set,
        dry,
    )
    .unwrap()
}
fn correct(b: &FakeCalendar, s: &dyn Store, set: &str) -> Result<(), String> {
    let rows = s.changes(Some(set), "owner").unwrap();
    stagecoach_matters::live::correct_run(
        b,
        s,
        "action",
        "waiting",
        &Default::default(),
        "undo",
        &rows,
    )
}
#[test]
fn dry_run_links_to_its_planned_create_and_leaves_every_store_empty() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "dry", true);
    intake(&mut run, &fixture("first", None), Kind::UserAction);
    intake(&mut run, &fixture("next", Some("first")), Kind::Waiting);
    assert!(run.plan[0].contains("create"));
    assert!(run.plan[1].contains("ask"));
    assert_eq!(&*b.todo_reads.borrow(), &["action", "waiting"]);
    assert!(s.matters().unwrap().is_empty());
    assert!(s.calendar_changes().unwrap().is_empty());
    assert!(b.events.borrow().is_empty());
}
#[test]
fn undo_censuses_both_lists_once_for_consecutive_independent_matters() {
    let (backend, store) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&backend, &store, "two", false);
    for key in ["first", "second"] {
        assert!(intake(&mut run, &fixture(key, None), Kind::UserAction));
    }
    drop(run);
    assert_eq!(store.matters().unwrap().len(), 2);
    backend.todo_reads.borrow_mut().clear();
    correct(&backend, &store, "two").unwrap();
    assert_eq!(&*backend.todo_reads.borrow(), &["action", "waiting"]);
    assert!(store.matters().unwrap().is_empty());
}

#[test]
fn intake_links_reopens_and_corrects_a_whole_set_once() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let first = fixture("first", None);
    {
        let mut run = session(&b, &s, "source", false);
        intake(&mut run, &first, Kind::Waiting);
        assert!(b.events.borrow()[0].due.is_none());
        intake(&mut run, &fixture("ask", Some("first")), Kind::UserAction);
        assert_eq!(b.events.borrow().len(), 2);
        assert_eq!(b.events.borrow()[0].status.as_deref(), Some("CANCELLED"));
        assert_ne!(b.events.borrow()[0].uid, b.events.borrow()[1].uid);
    }
    let record = s.matters().unwrap().pop().unwrap();
    assert_eq!(record.matter.mails.len(), 2);
    let rows = s.changes(Some("source"), "owner").unwrap();
    assert_eq!(rows.len(), 5);
    b.todo_reads.borrow_mut().clear();
    correct(&b, &s, "source").unwrap();
    assert_eq!(&*b.todo_reads.borrow(), &["action", "waiting"]);
    let corrections = s.changes(Some("undo"), "owner").unwrap();
    assert_eq!(corrections.len(), 2); // One conditional cancel and one metadata commit.
    assert!(corrections
        .iter()
        .all(|row| matches!(row, ChangeRecord::Calendar(c)
        if c.reverses.is_some() && c.undone_by.is_none() && c.undo.is_none())));
    assert_eq!(b.events.borrow().len(), 2);
    assert!(b
        .events
        .borrow()
        .iter()
        .all(|e| e.status.as_deref() == Some("CANCELLED")));
    assert!(s.matters().unwrap().is_empty());
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "second", false);
    intake(&mut run, &first, Kind::UserAction);
    drop(run);
    b.events.borrow_mut()[0].status = Some("COMPLETED".into());
    let run = session(&b, &s, "reopen", false);
    assert_eq!(s.matters().unwrap()[0].matter.state, State::Done);
    // Refresh the private source too: this is a server-side edit.
    drop(run);
    let mut edited = b.events.borrow()[0].clone();
    edited.completed = Some("2026-11-25T00:00:00Z".into());
    edited.source = Some(stagecoach_calendula::source::render(&edited, None).unwrap());
    b.events.borrow_mut()[0] = edited;
    let mut run = session(&b, &s, "reopen", false);
    intake(&mut run, &fixture("news", Some("first")), Kind::Reference);
    assert_eq!(b.events.borrow()[0].status.as_deref(), Some("COMPLETED"));
    assert_eq!(s.matters().unwrap()[0].matter.mails.len(), 2);
}
#[test]
fn phone_fields_turn_and_deletion_answers_survive_a_sync() {
    let (mut b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    intake(
        &mut session(&b, &s, "one", false),
        &fixture("first", None),
        Kind::UserAction,
    );
    let mut event = b.events.borrow()[0].clone();
    event.title = "Owner title".into();
    event.description = Some("Owner notes".into());
    event.due = None;
    event.calendar = "waiting".into();
    event.source = Some(stagecoach_calendula::source::render(&event, None).unwrap());
    b.events.borrow_mut()[0] = event;
    drop(session(&b, &s, "two", false));
    let view = briefing(&s).unwrap();
    assert_eq!(view["waiting"][0]["title"], "Owner title");
    assert_eq!(view["waiting"][0]["next_step"], "Owner notes");
    assert!(view["waiting"][0]["due"].is_null());
    intake(
        &mut session(&b, &s, "three", false),
        &fixture("next", Some("first")),
        Kind::UserAction,
    );
    assert_eq!(
        b.events.borrow()[0].description.as_deref(),
        Some("Owner notes")
    );
    assert!(b.events.borrow()[0].due.is_none());
    b.events.borrow_mut().clear();
    b.unreadable_todos.push("unknown".into());
    drop(session(&b, &s, "partial", false));
    assert!(s.matters().unwrap()[0].question.is_none());
    b.unreadable_todos.clear();
    let mut run = session(&b, &s, "deleted", false);
    let r = s.matters().unwrap().pop().unwrap();
    let q = r.question.unwrap();
    assert_eq!(q.prompt.text, DELETED);
    assert_eq!(q.prompt.answers, vec![Answer::Cancel, Answer::Restore]);
    run.answer(&r.matter.uid, &q.prompt.id, Answer::Restore)
        .unwrap();
    assert_eq!(b.events.borrow()[0].title, "Owner title");
    assert!(run
        .answer(&r.matter.uid, &q.prompt.id, Answer::Cancel)
        .is_err());
    drop(run);
    b.events.borrow_mut().clear();
    let mut run = session(&b, &s, "deleted-again", false);
    let r = s.matters().unwrap().pop().unwrap();
    run.answer(
        &r.matter.uid,
        &r.question.unwrap().prompt.id,
        Answer::Cancel,
    )
    .unwrap();
    assert_eq!(s.matters().unwrap()[0].matter.state, State::Cancelled);
}
#[test]
fn quoted_alias_and_sent_references_ask_once_and_link_the_next_reply() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "one", false);
    intake(&mut run, &fixture("first", None), Kind::UserAction);
    let mut quote = fixture("quoted", Some("first"));
    quote.body_text = "> 发件人：Owner <OWNER@example.test>".into();
    intake(&mut run, &quote, Kind::Reference);
    assert_eq!(
        s.matters().unwrap()[0]
            .question
            .as_ref()
            .unwrap()
            .prompt
            .text,
        REPLIED
    );
    let mut sent = fixture("sent", Some("unknown"));
    sent.envelope.at.folder = "Sent".into();
    sent.references = vec![MailKey("first".into())];
    let mail = FakeMail::new([sent]);
    run.apply_sent(
        stagecoach_matters::live::read_sent(&s, &mail, false)
            .unwrap()
            .0,
    )
    .unwrap();
    let r = s.matters().unwrap().pop().unwrap();
    run.answer(&r.matter.uid, &r.question.unwrap().prompt.id, Answer::Wait)
        .unwrap();
    run.apply_sent(
        stagecoach_matters::live::read_sent(&s, &mail, false)
            .unwrap()
            .0,
    )
    .unwrap();
    intake(
        &mut run,
        &fixture("other-side", Some("sent")),
        Kind::Reference,
    );
    let r = s.matters().unwrap().pop().unwrap();
    assert_eq!(r.calendar, "waiting");
    assert!(r.question.is_none());
    assert_eq!(r.cache.mails.len(), 4);
    assert_eq!(r.cache.mails[2].folder.as_deref(), Some("Sent"));
}
#[test]
fn memory_retry_keeps_closed_state_and_supersedes_the_previous_outcome() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    intake(
        &mut session(&b, &s, "one", false),
        &fixture("first", None),
        Kind::UserAction,
    );
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("nmem");
    let cfg = stagecoach_matters::mem::Config {
        nmem: Some(binary.clone()),
        space: "fixture".into(),
    };
    b.events.borrow_mut()[0].status = Some("COMPLETED".into());
    assert!(session(&b, &s, "two", false).memories(&cfg).is_err());
    let mut record = s.matters().unwrap().pop().unwrap();
    assert_eq!(record.matter.state, State::Done);
    assert!(!record.cache.outcomes.is_empty());
    record.mem_pointer = Some("older".into());
    s.save_matter(&record).unwrap();
    fs::write(&binary,r#"#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
a=sys.argv[1:]
assert a[:2]==["--json","m"] and a[-2:]==["--space","fixture"] and os.environ["NMEM_AGENT_ID"]=="stagecoach"
with Path(__file__).with_suffix(".log").open("a") as f: print(json.dumps(a),file=f)
if a[2]=="search": print(json.dumps({"memories":[{"id":"older","labels":[a[3]]}]}))
elif a[2]=="add":
 assert a[a.index("--importance")+1]=="0.6" and a[a.index("--unit-type")+1]=="event"
 print('{"id":"newer"}')
else:
 assert a[2:5]==["supersede","older","newer"]
 print('{}')
"#).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    session(&b, &s, "three", false).memories(&cfg).unwrap();
    session(&b, &s, "four", false).memories(&cfg).unwrap();
    assert_eq!(
        fs::read_to_string(binary.with_extension("log"))
            .unwrap()
            .lines()
            .count(),
        3
    );
    assert_eq!(
        s.matters().unwrap()[0].mem_pointer.as_deref(),
        Some("newer")
    );
}

#[test]
fn later_runs_take_deferred_matters_without_exceeding_the_undo_cap() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "full", false);
    for k in 0..10 {
        assert!(intake(
            &mut run,
            &fixture(&format!("m{k}"), None),
            Kind::UserAction
        ));
    }
    let deferred = fixture("deferred", None);
    assert!(!intake(&mut run, &deferred, Kind::UserAction));
    drop(run);
    assert_eq!(s.changes(Some("full"), "owner").unwrap().len(), 20);
    assert!(intake(
        &mut session(&b, &s, "next", false),
        &deferred,
        Kind::UserAction
    ));
    assert_eq!(s.matters().unwrap().len(), 11);
}

#[test]
fn stale_phone_revision_defers_the_list_move_without_creating_a_copy() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    intake(
        &mut session(&b, &s, "first", false),
        &fixture("first", None),
        Kind::Waiting,
    );
    let mut run = session(&b, &s, "conflict", false);
    b.events.borrow_mut()[0].revision = Some("phone-revision".into());
    let m = fixture("reply", Some("first"));
    let v = Verdict {
        key: m.envelope.key.clone(),
        body: VerdictBody::Judged {
            kind: Kind::UserAction,
            folder: None,
            content_class: "action".into(),
            next_step: "Check".into(),
            deadline: None,
            suggest_delete: false,
            events: vec![],
            attachment_unread: false,
        },
        score: None,
        at: 0,
        model: "fixture".into(),
        policy: "fixture".into(),
    };
    assert!(
        run.intake(&m, &v, "2026-11-25".parse().unwrap(), &[])
            .unwrap()
            != IntakeOutcome::Applied
    );
    assert_eq!(b.events.borrow().len(), 1);
    assert_eq!(b.events.borrow()[0].calendar, "waiting");
    assert_eq!(s.matters().unwrap()[0].cache.mails.len(), 1);
}

#[test]
fn legacy_card_todo_is_adopted_without_changing_its_uid_or_owner_fields() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let source = fixture("first", None);
    // Make a VTODO with the identity used by the pre-matter card action.
    let mut old:Event=serde_json::from_value(json!({"id":"","uid":"stagecoach-mail-first","recurrence_id":null,"recurring":false,"component":"todo","timezone":null,"organizer":null,"sequence":0,"status":null,"transparency":null,"calendar":"waiting","title":"Owner title","description":"Leave this note","attendees":[],"busy":false})).unwrap();
    old.priority = Some(4);
    execute_in_set(&b, &s, Write::Create(old), Some("old-card")).unwrap();
    assert!(intake(
        &mut session(&b, &s, "new", false),
        &source,
        Kind::UserAction
    ));
    assert_eq!(b.events.borrow().len(), 1);
    let record = s.matters().unwrap().pop().unwrap();
    assert_eq!(record.matter.uid, "stagecoach-mail-first");
    assert_eq!(record.calendar, "waiting");
    assert_eq!(
        record.details().next_step.as_deref(),
        Some("Leave this note")
    );
    assert_eq!(s.changes(Some("new"), "owner").unwrap().len(), 1);
}

#[test]
fn an_answer_links_a_decision_to_the_existing_memory_found_by_search() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "decision", false);
    intake(&mut run, &fixture("first", None), Kind::UserAction);
    intake(&mut run, &fixture("reply", Some("first")), Kind::Waiting);
    let r = s.matters().unwrap().pop().unwrap();
    run.answer(
        &r.matter.uid,
        &r.question.unwrap().prompt.id,
        Answer::KeepOpen,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("nmem");
    fs::write(&binary,r#"#!/usr/bin/env python3
import json, sys
from pathlib import Path
a=sys.argv[1:]
with Path(__file__).with_suffix(".log").open("a") as f: print(a[2], file=f)
if a[2]=="search": print(json.dumps({"memories":[{"id":"unrelated","labels":["other"]},{"id":"source","labels":[a[3]]}]}))
elif a[2]=="add":
 assert a[a.index("--unit-type")+1]=="decision"
 print('{"id":"decision-id"}')
else:
 assert a[2:6]==["link","add","decision-id","source"]
 print('{}')
"#).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    run.memories(&stagecoach_matters::mem::Config {
        nmem: Some(binary.clone()),
        space: "fixture".into(),
    })
    .unwrap();
    assert_eq!(
        fs::read_to_string(binary.with_extension("log")).unwrap(),
        "search\nadd\nlink\n"
    );
    assert_eq!(
        s.matters().unwrap()[0].mem_pointer.as_deref(),
        Some("decision-id")
    );
}

#[test]
fn github_mirrors_are_excluded_by_list_id_regardless_of_sender() {
    let (calendar, store) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&calendar, &store, "sync", false);
    let mut mirror = fixture("mirror", None);
    mirror.list_id = Some("Project <project.github.com>".into());
    intake(&mut run, &mirror, Kind::UserAction);
    assert!(store.matters().unwrap().is_empty());

    let mut original = fixture("original", None);
    original.envelope.from_addr = "notifications@example.test".into();
    intake(&mut run, &original, Kind::UserAction);
    mirror.in_reply_to.push(original.envelope.key.clone());
    intake(&mut run, &mirror, Kind::Reference);
    let records = store.matters().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].matter.mails.len(), 1);
    assert_eq!(records[0].matter.mails[0].key, original.envelope.key);
}

#[test]
fn interrupted_request_does_not_replay_or_block_an_unrelated_create() {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    for after_submission in [false, true] {
        let b = calendar();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let s = stagecoach_store::SqliteStore::open(&path).unwrap();
        let mut run = Session::open(
            &b,
            &s,
            stagecoach_matters::live::ListScope {
                action: "action",
                waiting: "waiting",
                groups: &Default::default(),
            },
            "one",
            false,
        )
        .unwrap();
        b.panic_after_write.set(true);
        assert!(catch_unwind(AssertUnwindSafe(|| intake(
            &mut run,
            &fixture("first", None),
            Kind::UserAction
        )))
        .is_err());
        if !after_submission {
            b.events.borrow_mut().clear();
        }
        drop(run);
        drop(s);
        let s = stagecoach_store::SqliteStore::open(&path).unwrap();
        let mut next = Session::open(
            &b,
            &s,
            stagecoach_matters::live::ListScope {
                action: "action",
                waiting: "waiting",
                groups: &Default::default(),
            },
            "next",
            false,
        )
        .unwrap();
        assert!(intake(
            &mut next,
            &fixture("unrelated", None),
            Kind::UserAction
        ));
        assert_eq!(b.events.borrow().len(), 1 + usize::from(after_submission));
    }
}

#[test]
fn reconfiguration_freezes_old_list_with_or_without_a_phone_copy() {
    for present in [true, false] {
        let (mut b, s) = (calendar(), SqliteStore::in_memory().unwrap());
        intake(
            &mut session(&b, &s, "one", false),
            &fixture("first", None),
            Kind::UserAction,
        );
        let todo = b.events.borrow_mut().pop().unwrap();
        drop(session(&b, &s, "missing", false));
        let r = s.matters().unwrap().pop().unwrap();
        if present {
            b.events.borrow_mut().push(todo);
        }
        let mut replacement = b.calendars[0].clone();
        replacement.id = "new".into();
        b.calendars.push(replacement);
        let mut run = Session::open(
            &b,
            &s,
            stagecoach_matters::live::ListScope {
                action: "new",
                waiting: "waiting",
                groups: &Default::default(),
            },
            "next",
            false,
        )
        .unwrap();
        assert!(run.plan[0].contains("outside"));
        for answer in [Answer::Cancel, Answer::Restore] {
            assert!(run
                .answer(
                    &r.matter.uid,
                    &r.question.as_ref().unwrap().prompt.id,
                    answer
                )
                .is_err());
        }
        assert!(!intake(
            &mut run,
            &fixture("ask", Some("first")),
            Kind::UserAction
        ));
        assert_eq!(b.events.borrow().len(), usize::from(present));
        drop(run);
        if present {
            b.events.borrow_mut()[0].calendar = "new".into();
            let mut back = Session::open(
                &b,
                &s,
                stagecoach_matters::live::ListScope {
                    action: "new",
                    waiting: "waiting",
                    groups: &Default::default(),
                },
                "back",
                false,
            )
            .unwrap();
            assert!(intake(
                &mut back,
                &fixture("ask", Some("first")),
                Kind::UserAction
            ));
            assert_eq!(s.matters().unwrap()[0].calendar, "new");
        }
    }
}

#[test]
fn census_confirms_a_phone_move_between_list_reads() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    intake(
        &mut session(&b, &s, "first", false),
        &fixture("one", None),
        Kind::Waiting,
    );
    b.todo_reads.borrow_mut().clear();
    b.after_todo_read.replace(Some(Box::new(|b| {
        b.events.borrow_mut()[0].calendar = "action".into()
    })));
    drop(session(&b, &s, "next", false));
    assert_eq!(
        &*b.todo_reads.borrow(),
        &["action", "waiting", "action", "waiting"]
    );
    assert_eq!(s.matters().unwrap()[0].calendar, "action");
    assert!(s.matters().unwrap()[0].question.is_none());
}

#[test]
fn unresolved_replies_preserve_the_deletion_choice_and_unrelated_intake() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    intake(
        &mut session(&b, &s, "first", false),
        &fixture("one", None),
        Kind::UserAction,
    );
    b.events.borrow_mut().clear();
    let mut run = session(&b, &s, "later", false);
    let q = s.matters().unwrap()[0].question.clone().unwrap();
    for kind in [Kind::Waiting, Kind::UserAction] {
        assert!(!intake(&mut run, &fixture("reply", Some("one")), kind));
    }
    assert!(!intake(
        &mut run,
        &fixture("news", Some("one")),
        Kind::Reference
    ));
    assert_eq!(s.matters().unwrap()[0].cache.mails.len(), 1);
    assert!(intake(&mut run, &fixture("other", None), Kind::UserAction));
    assert_eq!(s.matters().unwrap()[0].question.as_ref(), Some(&q));
    assert_eq!(b.events.borrow().len(), 1);
}

#[test]
fn new_owner_ask_withdraws_the_old_wait_answer() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "one", false);
    intake(&mut run, &fixture("first", None), Kind::UserAction);
    intake(&mut run, &fixture("waiting", Some("first")), Kind::Waiting);
    let r = s.matters().unwrap().pop().unwrap();
    let mut later = fixture("later", Some("first"));
    later.envelope.date = "2026-11-26T09:00:00Z".into();
    let mut new_ask = verdict(&later, Kind::UserAction);
    if let VerdictBody::Judged { next_step, .. } = &mut new_ask.body {
        *next_step = "Send the payment receipt".into();
    }
    run.intake(&later, &new_ask, "2026-11-26".parse().unwrap(), &[])
        .unwrap();
    assert_eq!(
        matter::reference::body(b.events.borrow()[0].description.as_deref()),
        Some("Send the payment receipt")
    );
    assert!(run
        .answer(&r.matter.uid, &r.question.unwrap().prompt.id, Answer::Wait)
        .is_err());
    assert_eq!(b.todos("waiting").unwrap().todos.len(), 0);
    assert_eq!(b.todos("action").unwrap().todos.len(), 1);
}

#[test]
fn preview_matches_capacity_and_preserved_phone_fields() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    intake(
        &mut session(&b, &s, "old", false),
        &fixture("first", None),
        Kind::UserAction,
    );
    b.events.borrow_mut()[0].due = None;
    let mut plans = vec![];
    for dry in [true, false] {
        let mut run = session(&b, &s, "new", dry);
        intake(&mut run, &fixture("reply", Some("first")), Kind::UserAction);
        assert!(!run.plan.last().unwrap().contains("due "));
        for i in 0..11 {
            intake(
                &mut run,
                &fixture(&format!("independent-{i}"), None),
                Kind::UserAction,
            );
        }
        plans.push(run.plan);
    }
    assert_eq!(plans[0], plans[1]);
    assert_eq!(
        plans[1].iter().filter(|s| s.starts_with("Defer")).count(),
        2
    );
}

#[test]
fn revised_phone_step_refuses_both_old_answers() {
    for answer in [Answer::KeepOpen, Answer::Wait] {
        let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
        let mut run = session(&b, &s, "ask", false);
        intake(&mut run, &fixture("one", None), Kind::UserAction);
        intake(&mut run, &fixture("two", Some("one")), Kind::Waiting);
        let r = s.matters().unwrap().pop().unwrap();
        b.events.borrow_mut()[0].description = Some("Sign NEW contract".into());
        b.events.borrow_mut()[0].revision = Some("phone".into());
        let q = r.question.unwrap();
        assert!(run.answer(&r.matter.uid, &q.prompt.id, answer).is_err());
        drop(run);
        let mut run = session(&b, &s, "refresh", false);
        assert!(s.matters().unwrap()[0].question.is_none());
        assert!(run.answer(&r.matter.uid, &q.prompt.id, answer).is_err());
        assert_eq!(
            b.todos("action").unwrap().todos[0].description.as_deref(),
            Some("Sign NEW contract")
        );
        assert!(b.todos("waiting").unwrap().todos.is_empty());
    }
}

#[test]
fn failed_sent_reads_retry_and_successful_headers_are_read_once() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let sent = |key: &str, parent: &str| {
        let mut m = fixture(key, Some(parent));
        m.envelope.at.folder = "Sent".into();
        m
    };
    let bad = sent("1", "first");
    let mail = FakeMail::new([bad.clone(), sent("2", "first"), sent("3", "later")]);
    mail.unreadable(bad.envelope.at.clone());
    let mut run = session(&b, &s, "first", false);
    intake(&mut run, &fixture("first", None), Kind::UserAction);
    run.apply_sent(
        stagecoach_matters::live::read_sent(&s, &mail, false)
            .unwrap()
            .0,
    )
    .unwrap();
    assert_eq!(s.matters().unwrap()[0].cache.mails.len(), 2);
    assert_eq!(mail.read_calls().len(), 3);
    drop(run);
    let mut run = session(&b, &s, "next", false);
    intake(&mut run, &fixture("later", None), Kind::UserAction);
    run.apply_sent(
        stagecoach_matters::live::read_sent(&s, &mail, false)
            .unwrap()
            .0,
    )
    .unwrap();
    assert_eq!(mail.read_calls().len(), 4);
    assert_eq!(s.matters().unwrap()[1].cache.mails[1].key, "3");
}

#[test]
fn reply_first_adopts_phone_moved_card_and_refuses_two_candidates() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let old:Event=serde_json::from_value(json!({"id":"","uid":"stagecoach-mail-first","recurrence_id":null,"recurring":false,"component":"todo","timezone":null,"organizer":null,"sequence":0,"status":null,"transparency":null,"calendar":"waiting","title":"Owner title","description":"Owner step","attendees":[],"busy":false})).unwrap();
    let mut second = old.clone();
    second.uid = "stagecoach-mail-second".into();
    for item in [old, second] {
        execute_in_set(&b, &s, Write::Create(item), Some("card")).unwrap();
    }
    b.events.borrow_mut()[0].calendar = "action".into();
    b.events.borrow_mut()[0].id = "phone.ics".into();
    let mut run = session(&b, &s, "sync", false);
    let mut reply = fixture("reply", Some("first"));
    reply.references.push(MailKey("second".into()));
    assert!(
        run.intake(
            &reply,
            &verdict(&reply, Kind::UserAction),
            "2026-11-25".parse().unwrap(),
            &[]
        )
        .unwrap()
            != IntakeOutcome::Applied
    );
    reply.references.clear();
    intake(&mut run, &reply, Kind::UserAction);
    intake(&mut run, &fixture("first", None), Kind::UserAction);
    let r = s.matters().unwrap().pop().unwrap();
    assert_eq!(b.events.borrow().len(), 2);
    assert_eq!(r.matter.uid, "stagecoach-mail-first");
    assert_eq!(r.calendar, "action");
    assert_eq!(r.details().next_step.as_deref(), Some("Owner step"));
    assert_eq!(r.cache.mails.len(), 2);
}

#[test]
fn memory_space_change_and_partial_link_retry_reuse_the_added_id() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    intake(
        &mut session(&b, &s, "first", false),
        &fixture("first", None),
        Kind::UserAction,
    );
    let mut r = s.matters().unwrap().pop().unwrap();
    r.mem_pointer = Some("other-space-id".into());
    r.cache.mem_space = Some("old-space".into());
    s.save_matter(&r).unwrap();
    b.events.borrow_mut()[0].status = Some("COMPLETED".into());
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("nmem");
    fs::write(
        &bin,
        r#"#!/usr/bin/env python3
import json,sys
from pathlib import Path
a=sys.argv[1:]
p=Path(__file__).with_suffix(".log")
with p.open("a") as f: print(a[2],file=f)
assert a[-1]=="new-space"
if a[2]=="search": print(json.dumps({"memories":[{"id":"local","labels":[a[3]]}]}))
elif a[2]=="add": print('{"id":"made"}')
else:
 assert a[2:5]==["supersede","local","made"]
 if p.read_text().count("supersede")==1: sys.exit(1)
 print("{}")
"#,
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let config = stagecoach_matters::mem::Config {
        nmem: Some(bin.clone()),
        space: "new-space".into(),
    };
    assert!(session(&b, &s, "one", false).memories(&config).is_err());
    session(&b, &s, "two", false).memories(&config).unwrap();
    assert_eq!(
        fs::read_to_string(bin.with_extension("log")).unwrap(),
        "search\nadd\nsupersede\nsearch\nsupersede\n"
    );
    let r = s.matters().unwrap().pop().unwrap();
    assert_eq!(r.cache.mem_space.as_deref(), Some("new-space"));
    assert_eq!(r.mem_pointer.as_deref(), Some("made"));
}

#[test]
fn stalled_memory_process_times_out_outside_the_operation_lock() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{Duration, Instant},
    };
    let b = calendar();
    let dir = tempfile::tempdir().unwrap();
    let s = stagecoach_store::SqliteStore::open(dir.path().join("state")).unwrap();
    let mut run = Session::open(
        &b,
        &s,
        stagecoach_matters::live::ListScope {
            action: "action",
            waiting: "waiting",
            groups: &Default::default(),
        },
        "first",
        false,
    )
    .unwrap();
    intake(&mut run, &fixture("first", None), Kind::UserAction);
    drop(run);
    b.events.borrow_mut()[0].status = Some("COMPLETED".into());
    let bin = dir.path().join("nmem");
    fs::write(
        &bin,
        r#"#!/usr/bin/env python3
from pathlib import Path
import fcntl,time
d=Path(__file__).parent
with (d/"state.lock").open("r+") as lock:
 fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
 (d/"acquired").touch()
time.sleep(60)
"#,
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let config = stagecoach_matters::mem::Config {
        nmem: Some(bin),
        space: "test".into(),
    };
    let start = Instant::now();
    let run = Session::open(
        &b,
        &s,
        stagecoach_matters::live::ListScope {
            action: "action",
            waiting: "waiting",
            groups: &Default::default(),
        },
        "mem",
        false,
    )
    .unwrap();
    assert!(run.memories(&config).unwrap_err().contains("timed out"));
    assert!(start.elapsed() < Duration::from_secs(12));
    assert!(dir.path().join("acquired").exists());
    assert_eq!(s.matters().unwrap()[0].cache.outcomes.len(), 1);
}

#[test]
fn deletion_answers_reconfirm_both_lists_at_the_time_of_the_answer() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    intake(
        &mut session(&b, &s, "old", false),
        &fixture("first", None),
        Kind::UserAction,
    );
    let mut old = b.events.borrow_mut().pop().unwrap();
    let mut run = session(&b, &s, "deleted", false);
    let r = s.matters().unwrap().pop().unwrap();
    old.calendar = "waiting".into();
    b.events.borrow_mut().push(old);
    for answer in [Answer::Cancel, Answer::Restore] {
        assert!(run
            .answer(
                &r.matter.uid,
                &r.question.as_ref().unwrap().prompt.id,
                answer
            )
            .is_err());
    }
    assert_eq!(b.events.borrow().len(), 1);
    assert_eq!(s.matters().unwrap()[0].matter.state, State::Open);
}

#[test]
fn mixed_set_phone_edit_preserves_briefing_link_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let b = calendar();
    let m = fixture("one", None);
    let s = stagecoach_store::SqliteStore::open(&path).unwrap();
    let mail = FakeMail::new([m.clone()]);
    stagecoach_journal::Mover::new(&mail, &s, Vec::<String>::new())
        .with_set(Some("mixed"), None)
        .move_mail(&m.envelope.key, INBOX, ARCHIVE, "sync")
        .unwrap();
    let mut run = Session::open(
        &b,
        &s,
        stagecoach_matters::live::ListScope {
            action: "action",
            waiting: "waiting",
            groups: &Default::default(),
        },
        "mixed",
        false,
    )
    .unwrap();
    intake(&mut run, &m, Kind::UserAction);
    drop(run);
    drop(s);
    let s = stagecoach_store::SqliteStore::open(&path).unwrap();
    b.events.borrow_mut()[0].title = "Phone".into();
    b.events.borrow_mut()[0].revision = Some("phone-edit".into());
    let metadata = s.calendar_changes().unwrap().pop().unwrap();
    assert!(correct(&b, &s, metadata.set_id.as_deref().unwrap()).is_err());
    assert_eq!(b.events.borrow()[0].title, "Phone");
    assert!(s
        .calendar_change(metadata.id)
        .unwrap()
        .unwrap()
        .undone_by
        .is_none());
    assert_eq!(
        briefing(&s).unwrap()["user_action"][0]["mails"][0]["folder"],
        ARCHIVE
    );
}

#[test]
fn uncertain_mail_move_is_explicit_in_the_briefing() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let m = fixture("one", None);
    intake(&mut session(&b, &s, "one", false), &m, Kind::UserAction);
    let id = s
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &m.envelope.key,
                from: INBOX,
                to: ARCHIVE,
                via: "sync",
                at: 1,
                set_id: Some("mail"),
                label: None,
            },
            None,
        )
        .unwrap();
    s.finish_move(id, MoveState::Unverified).unwrap();
    s.record_rejected(stagecoach_types::MoveIntent {
        key: &m.envelope.key,
        from: ARCHIVE,
        to: "Work",
        via: "sync",
        at: 2,
        set_id: None,
        label: None,
    })
    .unwrap();
    assert_eq!(
        briefing(&s).unwrap()["user_action"][0]["mails"][0].get("folder"),
        Some(&serde_json::Value::Null)
    );
}

#[test]
fn transfer_and_undo_use_no_deletes_even_if_phone_removes_a_copy() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "before", false);
    intake(&mut run, &fixture("one", None), Kind::Waiting);
    drop(run);
    let old = b.events.borrow()[0].clone();
    assert!(execute_in_set(
        &b,
        &s,
        Write::Delete {
            calendar: old.calendar,
            id: old.id,
            revision: old.revision.unwrap()
        },
        Some("delete")
    )
    .is_err());
    let mut run = session(&b, &s, "transfer", false);
    b.before_delete
        .replace(Some(Box::new(|_| panic!("unexpected delete"))));
    intake(&mut run, &fixture("ask", Some("one")), Kind::UserAction);
    drop(run);
    let receipt = s.calendar_changes().unwrap().pop().unwrap();
    // The missing destination makes a correction unsafe.
    b.events.borrow_mut().retain(|e| e.calendar == "waiting");
    assert!(correct(&b, &s, receipt.set_id.as_deref().unwrap()).is_err());
    assert_eq!(b.events.borrow().len(), 1);
    assert!(b.before_delete.borrow().is_some());
}

#[test]
fn sent_scan_never_backfills_beyond_newest_sixty() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let sent = |key: &str| {
        let mut m = fixture(key, Some("first"));
        m.envelope.at.folder = "Sent".into();
        m
    };
    let mail = FakeMail::new((0..70).map(|i| sent(&format!("k{i:02}"))));
    let mut run = session(&b, &s, "first", false);
    run.apply_sent(
        stagecoach_matters::live::read_sent(&s, &mail, false)
            .unwrap()
            .0,
    )
    .unwrap();
    assert_eq!(mail.read_calls().len(), 60);
    drop(run);
    let mut backdated = sent("late");
    backdated.envelope.date = "2026-11-01T00:00:00Z".into();
    mail.insert(backdated);
    let mut run = session(&b, &s, "second", false);
    run.apply_sent(
        stagecoach_matters::live::read_sent(&s, &mail, false)
            .unwrap()
            .0,
    )
    .unwrap();
    assert_eq!(mail.read_calls().len(), 60);
    assert!(s.get_setting("matters.sent.header.late").unwrap().is_none());
}

#[test]
fn pending_create_blocks_the_same_mail_in_a_new_destination() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mail = fixture("first", None);
    let judge = |kind, set, dry| {
        session(&b, &s, set, dry).intake(
            &mail,
            &verdict(&mail, kind),
            "2026-11-25".parse().unwrap(),
            &[],
        )
    };
    b.next_mutation.replace(Some(Ok(CalendarMutation::Queued {
        object_id: "queued.ics".into(),
    })));
    let original = judge(Kind::Waiting, "original", false).unwrap_err();
    let receipts = s.calendar_changes().unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].calendar, "waiting");
    assert!(
        matches!(&original, stagecoach_matters::live::IntakeError::Calendar(CalendarError::Unverified { receipt_id, .. }) if *receipt_id == receipts[0].id)
    );
    assert!(original.to_string().contains(&format!(
        "in set original; inspect receipt {}",
        receipts[0].id
    )));

    for dry in [true, false] {
        assert_eq!(
            judge(Kind::UserAction, "replacement", dry)
                .unwrap_err()
                .to_string(),
            original.to_string()
        );
        assert_eq!(json!(s.calendar_changes().unwrap()), json!(receipts));
        assert!(s.matters().unwrap().is_empty());
        assert!(b.events.borrow().is_empty());
    }
}

#[test]
fn queued_create_is_linked_after_live_verification_without_resubmission() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let m = fixture("first", None);
    let mut run = session(&b, &s, "original", false);
    b.next_mutation.replace(Some(Ok(CalendarMutation::Queued {
        object_id: "queued.ics".into(),
    })));
    assert!(run
        .intake(
            &m,
            &verdict(&m, Kind::UserAction),
            "2026-11-25".parse().unwrap(),
            &[]
        )
        .unwrap_err()
        .to_string()
        .contains("original"));
    drop(run);
    let proposal = s.calendar_changes().unwrap()[0].proposed.clone().unwrap();
    let mut delivered = proposal.event;
    delivered.revision = Some("\"delivered\"".into());
    delivered.id = "queued.ics".into();
    delivered.source = Some(proposal.source);
    b.events.borrow_mut().push(delivered);
    let news = fixture("news", Some("first"));
    let plan = |dry| {
        let mut run = session(&b, &s, "later", dry);
        run.select_set("original", "cli", 0).unwrap();
        assert!(intake(&mut run, &m, Kind::UserAction));
        run.select_set("later", "cli", 0).unwrap();
        assert!(intake(&mut run, &news, Kind::Reference));
        run.plan
    };
    let preview = plan(true);
    assert!(s.matters().unwrap().is_empty());
    let before = s.calendar_changes().unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].set_id.as_deref(), Some("original"));
    assert!(matches!(
        before[0].mutation,
        Some(CalendarMutation::Queued { .. })
    ));
    assert_eq!(preview, plan(false));
    assert_eq!(b.events.borrow().len(), 1);
    let r = s.matters().unwrap().pop().unwrap();
    assert!(!r.cache.owner_due && !r.cache.owner_description);
    assert_eq!(
        r.cache.mails.iter().map(|m| &m.key).collect::<Vec<_>>(),
        [&m.envelope.key.0, &news.envelope.key.0]
    );
    assert_eq!(s.changes(Some("original"), "cli").unwrap().len(), 2);
    assert_eq!(s.changes(Some("later"), "cli").unwrap().len(), 1);
}

#[test]
fn ambiguous_tracked_thread_waits_while_independent_intake_proceeds() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "set", false);
    for key in ["one", "two"] {
        intake(&mut run, &fixture(key, None), Kind::Waiting);
    }
    let mut ambiguous = fixture("both", Some("one"));
    ambiguous.references.push(MailKey("two".into()));
    assert!(!intake(&mut run, &ambiguous, Kind::UserAction));
    let question = run.plan.last().unwrap();
    assert!(
        question.contains('?')
            && question.contains("stagecoach-matter-one")
            && question.contains("stagecoach-matter-two")
    );
    assert!(intake(
        &mut run,
        &fixture("independent", None),
        Kind::UserAction
    ));
    assert_eq!(s.matters().unwrap().len(), 3);
    assert_eq!(b.todos("waiting").unwrap().todos.len(), 2);
}

#[test]
fn older_sent_and_quoted_replies_cannot_ask_about_a_newer_step_in_either_delivery_order() {
    for sent_first in [true, false] {
        let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
        let mut run = session(&b, &s, "intake", false);
        intake(&mut run, &fixture("initial", None), Kind::UserAction);
        let mut old = fixture("sent", Some("initial"));
        old.envelope.at.folder = "Sent".into();
        let mail = FakeMail::new([old]);
        let mut latest = fixture("new", Some("initial"));
        latest.envelope.date = "2026-11-26T12:00:00Z".into();
        let mut stale = None;
        if sent_first {
            run.apply_sent(
                stagecoach_matters::live::read_sent(&s, &mail, false)
                    .unwrap()
                    .0,
            )
            .unwrap();
            stale = s.matters().unwrap()[0].question.clone();
            assert!(stale.is_some());
        }
        intake(&mut run, &latest, Kind::UserAction);
        if !sent_first {
            run.apply_sent(
                stagecoach_matters::live::read_sent(&s, &mail, false)
                    .unwrap()
                    .0,
            )
            .unwrap();
        }
        let mut quoted = fixture("quoted", Some("initial"));
        quoted.body_text = "From: Owner <owner@example.test>".into();
        intake(&mut run, &quoted, Kind::Reference);
        let r = s.matters().unwrap().pop().unwrap();
        assert!(r.question.is_none());
        assert_eq!(r.matter.mails.len(), 4);
        if let Some(q) = stale {
            assert!(run
                .answer(&r.matter.uid, &q.prompt.id, Answer::Wait)
                .is_err());
        }
        assert_eq!(b.todos("action").unwrap().todos.len(), 1);
        assert!(b.todos("waiting").unwrap().todos.is_empty());
    }
}

#[test]
fn sent_consumption_survives_receipt_undo_and_two_restarts() {
    let b = calendar();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state");
    let s = stagecoach_store::SqliteStore::open(&path).unwrap();
    let mut m = fixture("sent", Some("one"));
    m.envelope.at.folder = "Sent".into();
    let mail = FakeMail::new([m]);
    let mut run = Session::open(
        &b,
        &s,
        stagecoach_matters::live::ListScope {
            action: "action",
            waiting: "waiting",
            groups: &Default::default(),
        },
        "intake",
        false,
    )
    .unwrap();
    intake(&mut run, &fixture("one", None), Kind::UserAction);
    run.select_set("sent", "cli", 0).unwrap();
    run.apply_sent(
        stagecoach_matters::live::read_sent(&s, &mail, false)
            .unwrap()
            .0,
    )
    .unwrap();
    drop(run);
    let receipt = s.calendar_changes().unwrap().pop().unwrap();
    correct(&b, &s, receipt.set_id.as_deref().unwrap()).unwrap();
    drop(s);
    for _ in 0..2 {
        let s = stagecoach_store::SqliteStore::open(&path).unwrap();
        Session::open(
            &b,
            &s,
            stagecoach_matters::live::ListScope {
                action: "action",
                waiting: "waiting",
                groups: &Default::default(),
            },
            "next",
            false,
        )
        .unwrap()
        .apply_sent(
            stagecoach_matters::live::read_sent(&s, &mail, false)
                .unwrap()
                .0,
        )
        .unwrap();
        let r = s.matters().unwrap().pop().unwrap();
        assert!(r.question.is_none());
        assert_eq!(r.matter.mails.len(), 1);
    }
    assert_eq!(mail.read_calls().len(), 1);
}

#[test]
fn a_closed_set_refuses_new_metadata_and_calendar_requests() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "one", false);
    intake(&mut run, &fixture("one", None), Kind::UserAction);
    s.close_set("one", "cli", 0).unwrap();
    let mut sent = fixture("sent", Some("one"));
    sent.envelope.at.folder = "Sent".into();
    assert!(run.apply_sent(vec![sent]).is_err());
    let m = fixture("new", None);
    assert!(run
        .intake(
            &m,
            &verdict(&m, Kind::Waiting),
            "2026-11-25".parse().unwrap(),
            &[]
        )
        .is_err());
    assert_eq!(s.changes(Some("one"), "cli").unwrap().len(), 2);
    assert_eq!(b.events.borrow().len(), 1);
}

#[test]
fn undo_during_memory_search_is_superseded_after_restart() {
    memory_undo(true);
}

#[test]
fn delivered_decision_withdraws_after_restart_across_a_failed_final_commit() {
    memory_undo(false);
}

fn memory_undo(undo_during_search: bool) {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        thread,
        time::{Duration, Instant},
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let s = stagecoach_store::SqliteStore::open(&path).unwrap();
    let b = calendar();
    let mut run = Session::open(
        &b,
        &s,
        stagecoach_matters::live::ListScope {
            action: "action",
            waiting: "waiting",
            groups: &Default::default(),
        },
        "intake",
        false,
    )
    .unwrap();
    intake(&mut run, &fixture("one", None), Kind::UserAction);
    intake(&mut run, &fixture("wait", Some("one")), Kind::Waiting);
    let r = s.matters().unwrap().pop().unwrap();
    run.select_set("answer", "cli", 0).unwrap();
    run.answer(
        &r.matter.uid,
        &r.question.unwrap().prompt.id,
        Answer::KeepOpen,
    )
    .unwrap();
    drop(run);
    let receipt = s.calendar_changes().unwrap().pop().unwrap();
    let script = dir.path().join("nmem");
    fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json,sys,time
from pathlib import Path
d=Path(__file__).parent
a=sys.argv
if a[3]=='search':
 (d/'searching').touch()
 while not (d/'resume').exists(): time.sleep(.01)
 print(json.dumps({'memories':[{'id':p.name[4:],'labels':[a[4]]} for p in d.glob('mid-*')]}))
elif a[3]=='add':
 mid=a[a.index('--id')+1]
 (d/('mid-'+mid)).touch(exist_ok=False)
 print(json.dumps({'id':mid}))
else:
 assert a[3]=='supersede'
 (d/'superseded').write_text(a[4]+' '+a[5])
 print('{}')
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let config = stagecoach_matters::mem::Config {
        nmem: Some(script),
        space: "fixture".into(),
    };
    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let client = stagecoach_store::SqliteStore::open(&path).unwrap();
            stagecoach_matters::live::flush_memories(&client, &config).unwrap();
        });
        let start = Instant::now();
        while !dir.path().join("searching").exists() {
            assert!(start.elapsed() < Duration::from_secs(4));
            thread::sleep(Duration::from_millis(10));
        }
        if undo_during_search {
            correct(&b, &s, receipt.set_id.as_deref().unwrap()).unwrap();
        }
        fs::write(dir.path().join("resume"), "").unwrap();
        worker.join().unwrap();
    });
    if !undo_during_search {
        correct(&b, &s, receipt.set_id.as_deref().unwrap()).unwrap();
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("CREATE TRIGGER crash BEFORE UPDATE OF pointer ON matter_deliveries BEGIN SELECT RAISE(ABORT,'fixture failed final commit'); END").unwrap();
        assert!(stagecoach_matters::live::flush_memories(&s, &config).is_err());
        assert!(dir.path().join("superseded").exists());
        db.execute_batch("DROP TRIGGER crash").unwrap();
    }
    drop(s);
    let s = stagecoach_store::SqliteStore::open(path).unwrap();
    stagecoach_matters::live::flush_memories(&s, &config).unwrap();
    let superseded = fs::read_to_string(dir.path().join("superseded")).unwrap();
    let (original, withdrawal) = superseded.split_once(' ').unwrap();
    assert_eq!(withdrawal, format!("withdrawn-{original}"));
    assert_eq!(
        s.matters().unwrap()[0].mem_pointer.as_deref(),
        Some(withdrawal)
    );
    assert!(s.matter_deliveries().unwrap().is_empty());
}

#[test]
fn a_refused_update_replans_after_restart_and_keeps_the_phone_step() {
    let b = calendar();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let s = stagecoach_store::SqliteStore::open(&path).unwrap();
    let mut run = Session::open(
        &b,
        &s,
        stagecoach_matters::live::ListScope {
            action: "action",
            waiting: "waiting",
            groups: &Default::default(),
        },
        "first",
        false,
    )
    .unwrap();
    intake(&mut run, &fixture("first", None), Kind::UserAction);
    let m = fixture("new", Some("first"));
    let mut v = verdict(&m, Kind::UserAction);
    if let VerdictBody::Judged { next_step, .. } = &mut v.body {
        *next_step = "changed request".into();
    }
    let today = "2026-11-26".parse().unwrap();
    b.events.borrow_mut()[0].description = Some("phone step".into());
    b.events.borrow_mut()[0].revision = Some("new revision".into());
    assert!(run.intake(&m, &v, today, &[]).unwrap() != IntakeOutcome::Applied);
    assert!(intake(&mut run, &fixture("other", None), Kind::UserAction));
    drop(run);
    drop(s);
    let s = stagecoach_store::SqliteStore::open(&path).unwrap();
    let mut run = Session::open(
        &b,
        &s,
        stagecoach_matters::live::ListScope {
            action: "action",
            waiting: "waiting",
            groups: &Default::default(),
        },
        "later",
        false,
    )
    .unwrap();
    assert!(run.intake(&m, &v, today, &[]).unwrap() == IntakeOutcome::Applied);
    assert_eq!(
        b.events.borrow()[0].description.as_deref(),
        Some("phone step")
    );
    assert_eq!(s.matters().unwrap()[0].matter.mails.len(), 2);
}

#[test]
fn deletion_requires_the_same_absence_twice_and_an_existing_question_needs_one_census() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "first", false);
    intake(&mut run, &fixture("a", None), Kind::UserAction);
    intake(&mut run, &fixture("b", None), Kind::UserAction);
    drop(run);
    b.events.borrow_mut().remove(0);
    b.after_todo_read
        .replace(Some(Box::new(|b| b.events.borrow_mut().clear())));
    drop(session(&b, &s, "verify", false));
    let records = s.matters().unwrap();
    assert_eq!(records[0].question.as_ref().unwrap().prompt.text, DELETED);
    assert!(records[1].question.is_none());
    drop(session(&b, &s, "next", false));
    assert_eq!(
        s.matters().unwrap()[1]
            .question
            .as_ref()
            .unwrap()
            .prompt
            .text,
        DELETED
    );
    b.todo_reads.borrow_mut().clear();
    drop(session(&b, &s, "idle", false));
    assert_eq!(&*b.todo_reads.borrow(), &["action", "waiting"]);
}

#[test]
fn interrupted_transfer_freezes_all_replies_without_publishing_a_closure() {
    for after_cancellation in [false, true] {
        let b = calendar();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");
        let store = stagecoach_store::SqliteStore::open(&path).unwrap();
        let mut run = Session::open(
            &b,
            &store,
            stagecoach_matters::live::ListScope {
                action: "action",
                waiting: "waiting",
                groups: &Default::default(),
            },
            "first",
            false,
        )
        .unwrap();
        intake(&mut run, &fixture("first", None), Kind::Waiting);
        let transfer = fixture("transfer", Some("first"));
        if after_cancellation {
            let db = rusqlite::Connection::open(&path).unwrap();
            db.execute_batch("CREATE TRIGGER fail_metadata BEFORE INSERT ON matters BEGIN SELECT RAISE(ABORT,'failed metadata commit'); END").unwrap();
            assert!(run
                .intake(
                    &transfer,
                    &verdict(&transfer, Kind::UserAction),
                    "2026-11-25".parse().unwrap(),
                    &[]
                )
                .is_err());
            db.execute_batch("DROP TRIGGER fail_metadata").unwrap();
        } else {
            b.panic_after_write.set(true);
            assert!(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| intake(
                    &mut run,
                    &transfer,
                    Kind::UserAction
                )))
                .is_err()
            );
        }
        drop(run);
        drop(store);
        let store = stagecoach_store::SqliteStore::open(&path).unwrap();
        let mut run = Session::open(
            &b,
            &store,
            stagecoach_matters::live::ListScope {
                action: "action",
                waiting: "waiting",
                groups: &Default::default(),
            },
            "next",
            false,
        )
        .unwrap();
        let copy = b.events.borrow()[1].uid.clone();
        assert!(run
            .plan
            .iter()
            .any(|p| p.contains(&copy) && p.contains("stagecoach-matter-first")));
        assert!(!intake(&mut run, &transfer, Kind::UserAction));
        assert!(!intake(
            &mut run,
            &fixture("different", Some("first")),
            Kind::UserAction
        ));
        assert_eq!(store.matters().unwrap()[0].matter.state, State::Open);
        assert!(store.matter_deliveries().unwrap().is_empty());
        assert!(intake(
            &mut run,
            &fixture("elsewhere", None),
            Kind::UserAction
        ));
        assert_eq!(b.events.borrow().len(), 3);
    }
}

#[test]
fn sent_own_id_and_parent_must_agree_before_consumption() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "sync", false);
    intake(&mut run, &fixture("A", Some("S")), Kind::UserAction);
    intake(&mut run, &fixture("B", None), Kind::UserAction);
    intake(&mut run, &fixture("C", None), Kind::UserAction);
    let mut conflict = fixture("S", Some("B"));
    conflict.envelope.at.folder = "Sent".into();
    let mut other = fixture("independent", Some("C"));
    other.envelope.at.folder = "Sent".into();
    run.apply_sent(vec![conflict, other]).unwrap();
    assert!(run.plan.iter().any(|s| s.contains("Sent reply S")
        && s.contains("stagecoach-matter-A")
        && s.contains("stagecoach-matter-B")));
    for r in s.matters().unwrap() {
        if r.matter.uid.ends_with("-C") {
            assert!(r.question.is_some());
            assert_eq!(r.matter.mails.len(), 2);
        } else {
            assert!(r.question.is_none());
            assert_eq!(r.matter.mails.len(), 1);
            assert!(!s
                .has_sent_receipt(&r.matter.uid, &MailKey("S".into()))
                .unwrap());
        }
    }
}

#[test]
fn undo_wait_reissues_question_and_allows_a_fresh_transfer() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "one", false);
    intake(&mut run, &fixture("one", None), Kind::UserAction);
    intake(&mut run, &fixture("two", Some("one")), Kind::Waiting);
    let r = s.matters().unwrap().pop().unwrap();
    let old = r.question.unwrap().prompt.id;
    run.select_set("answer", "cli", 0).unwrap();
    run.answer(&r.matter.uid, &old, Answer::Wait).unwrap();
    let old_destination = b.todos("waiting").unwrap().todos[0].uid.clone();
    drop(run);
    let receipt = s.calendar_changes().unwrap().pop().unwrap();
    correct(&b, &s, receipt.set_id.as_deref().unwrap()).unwrap();
    let mut run = session(&b, &s, "again", false);
    for answer in [Answer::KeepOpen, Answer::Wait] {
        assert!(run.answer(&r.matter.uid, &old, answer).is_err());
    }
    let action_copies = b.todos("action").unwrap().todos;
    assert_eq!(action_copies.len(), 2);
    let active: Vec<_> = action_copies
        .iter()
        .filter(|e| e.status.as_deref() != Some("CANCELLED"))
        .collect();
    assert_eq!(active.len(), 1);
    assert_ne!(active[0].uid, r.matter.uid);
    let fresh = s
        .matters()
        .unwrap()
        .pop()
        .unwrap()
        .question
        .unwrap()
        .prompt
        .id;
    run.answer(&r.matter.uid, &fresh, Answer::Wait).unwrap();
    let dest = b.todos("waiting").unwrap().todos;
    assert_eq!(dest.len(), 2);
    assert_ne!(dest[0].uid, dest[1].uid);
    let old_copy = dest
        .iter()
        .find(|todo| todo.uid == old_destination)
        .unwrap();
    assert_eq!(old_copy.status.as_deref(), Some("CANCELLED"));
    let current = s.matters().unwrap().pop().unwrap();
    assert_ne!(current.todo_uid(), old_destination);
    assert!(dest
        .iter()
        .any(|todo| todo.uid == current.todo_uid() && todo.status.as_deref() != Some("CANCELLED")));
}

#[test]
fn completion_reversal_withdraws_delivered_and_suppresses_pending_memory() {
    use std::{fs, os::unix::fs::PermissionsExt};
    for delivered in [false, true] {
        let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
        intake(
            &mut session(&b, &s, "first", false),
            &fixture("one", None),
            Kind::UserAction,
        );
        let mut todo = b.events.borrow()[0].clone();
        todo.status = Some("COMPLETED".into());
        todo.completed = Some("2026-11-25T12:00:00Z".into());
        let revision = todo.revision.clone().unwrap();
        let receipt = execute_in_set(
            &b,
            &s,
            Write::Update {
                event: todo,
                revision,
            },
            Some("complete"),
        )
        .unwrap();
        drop(session(&b, &s, "observe", false));
        let delivery = s.matter_deliveries().unwrap().pop().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("nmem");
        fs::write(
            &binary,
            r#"#!/bin/sh
case "$3" in
search) printf '{"memories":[{"id":"closed","labels":["%s"]}]}' "$4";;
add) printf '{"id":"withdrawal"}';;
supersede) echo "$4 $5" > "$0.log"; echo '{}';;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let cfg = stagecoach_matters::mem::Config {
            nmem: Some(binary.clone()),
            space: "test".into(),
        };
        if delivered {
            assert!(s
                .claim_matter_delivery(&delivery.outcome.id, "test")
                .unwrap());
            s.finish_matter_delivery(&delivery, "test", "closed")
                .unwrap();
        }
        execute_in_set(&b, &s, Write::Undo(receipt.id), Some("undo")).unwrap();
        session(&b, &s, "reopen", false).memories(&cfg).unwrap();
        let r = s.matters().unwrap().pop().unwrap();
        assert_eq!(r.matter.state, State::Open);
        assert!(r.cache.outcomes.is_empty());
        assert_eq!(r.mem_pointer.as_deref(), delivered.then_some("withdrawal"));
        if delivered {
            assert_eq!(
                fs::read_to_string(binary.with_extension("log")).unwrap(),
                "closed withdrawal\n"
            );
        }
        assert!(s.matter_deliveries().unwrap().is_empty());
    }
}

#[test]
fn overlapping_memory_flushes_publish_one_outcome() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        thread,
        time::{Duration, Instant},
    };
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state");
    let store = stagecoach_store::SqliteStore::open(&db).unwrap();
    let b = calendar();
    let mut run = Session::open(
        &b,
        &store,
        stagecoach_matters::live::ListScope {
            action: "action",
            waiting: "waiting",
            groups: &Default::default(),
        },
        "one",
        false,
    )
    .unwrap();
    intake(&mut run, &fixture("one", None), Kind::UserAction);
    drop(run);
    b.events.borrow_mut()[0].status = Some("COMPLETED".into());
    drop(
        Session::open(
            &b,
            &store,
            stagecoach_matters::live::ListScope {
                action: "action",
                waiting: "waiting",
                groups: &Default::default(),
            },
            "observe",
            false,
        )
        .unwrap(),
    );
    let binary = dir.path().join("nmem");
    fs::write(
        &binary,
        r#"#!/bin/sh
echo "$3" >> "$0.log"
case "$3" in
search) while [ ! -f "$0.resume" ]; do sleep .01; done
printf '{"memories":[{"id":"previous","labels":["%s"]}]}' "$4";;
add) echo '{"id":"finished"}';;
supersede) echo '{}';;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let config = stagecoach_matters::mem::Config {
        nmem: Some(binary.clone()),
        space: "test".into(),
    };
    let flush = || {
        let client = stagecoach_store::SqliteStore::open(&db).unwrap();
        stagecoach_matters::live::flush_memories(&client, &config).unwrap();
    };
    thread::scope(|scope| {
        let first = scope.spawn(flush);
        let start = Instant::now();
        while !binary.with_extension("log").exists() {
            assert!(start.elapsed() < Duration::from_secs(4));
            thread::sleep(Duration::from_millis(10));
        }
        let (ready, started) = std::sync::mpsc::channel();
        let second = scope.spawn(move || {
            ready.send(()).unwrap();
            flush()
        });
        started.recv().unwrap();
        thread::sleep(Duration::from_millis(150));
        fs::write(binary.with_extension("resume"), "").unwrap();
        first.join().unwrap();
        second.join().unwrap();
    });
    assert_eq!(
        fs::read_to_string(binary.with_extension("log")).unwrap(),
        "search\nadd\nsupersede\n"
    );
    assert_eq!(
        store.matters().unwrap()[0].mem_pointer.as_deref(),
        Some("finished")
    );
    assert!(store.matter_deliveries().unwrap().is_empty());
}

#[test]
fn interrupted_wait_answer_freezes_its_matter_until_the_copy_is_removed() {
    let (backend, store) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&backend, &store, "ask", false);
    intake(&mut run, &fixture("first", None), Kind::UserAction);
    intake(&mut run, &fixture("waiting", Some("first")), Kind::Waiting);
    let record = store.matters().unwrap().pop().unwrap();
    let question = record.question.unwrap();
    backend.panic_after_write.set(true);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run.answer(
            &record.matter.uid,
            &question.prompt.id,
            Answer::Wait
        )))
        .is_err()
    );
    drop(run);
    let mut run = session(&backend, &store, "review", false);
    for answer in question.prompt.answers {
        assert!(run
            .answer(&record.matter.uid, &question.prompt.id, answer)
            .is_err());
    }
    let news = fixture("news", Some("first"));
    assert!(!intake(&mut run, &news, Kind::Reference));
    drop(run);
    backend
        .events
        .borrow_mut()
        .retain(|todo| todo.calendar == "action");
    assert!(intake(
        &mut session(&backend, &store, "resolved", false),
        &news,
        Kind::Reference
    ));
    assert!(store.matter_deliveries().unwrap().is_empty());
}

#[test]
fn grouped_census_tracks_phone_moves_and_freezes_unlisted_objects() {
    use stagecoach_matters::{live::ListGroups, MatterKind};
    let (mut b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    for name in ["school", "later", "personal"] {
        b.calendars.push(Calendar {
            id: name.into(),
            name: name.into(),
            timezone: None,
            components: None,
        });
    }
    let groups = ListGroups {
        action_lists: Some(vec!["action".into(), "school".into()]),
        waiting_lists: Some(vec!["waiting".into(), "later".into()]),
    };
    let open = || {
        Session::open(
            &b,
            &s,
            stagecoach_matters::live::ListScope {
                action: "action",
                waiting: "waiting",
                groups: &groups,
            },
            "run",
            false,
        )
        .unwrap()
    };
    let mut run = open();
    assert!(intake(&mut run, &fixture("first", None), Kind::UserAction));
    assert!(intake(&mut run, &fixture("other", None), Kind::Waiting));
    drop(run);
    assert_eq!(b.events.borrow()[0].calendar, "action");
    assert_eq!(b.events.borrow()[1].calendar, "waiting");
    for (list, kind) in [
        ("school", MatterKind::UserAction),
        ("later", MatterKind::Waiting),
    ] {
        b.events.borrow_mut()[0].calendar = list.into();
        b.todo_reads.borrow_mut().clear();
        drop(open());
        assert_eq!(
            &*b.todo_reads.borrow(),
            &["action", "later", "school", "waiting"]
        );
        let r = &s.matters().unwrap()[0];
        assert_eq!(r.calendar, list);
        assert_eq!(r.matter.kind, kind);
    }
    let mut hidden = b.events.borrow_mut().remove(0);
    drop(open());
    let r = &s.matters().unwrap()[0];
    let stale = r.question.as_ref().unwrap();
    assert_eq!(stale.prompt.text, DELETED);
    let mut answer_session = open();
    hidden.calendar = "personal".into();
    b.events.borrow_mut().push(hidden);
    for answer in [Answer::Cancel, Answer::Restore] {
        assert!(answer_session
            .answer(&r.matter.uid, &stale.prompt.id, answer)
            .is_err());
    }
    drop(answer_session);
    let mut frozen = open();
    assert!(frozen.plan.iter().any(|line| line.contains("personal")));
    assert!(!intake(
        &mut frozen,
        &fixture("reply", Some("first")),
        Kind::UserAction
    ));
    for answer in [Answer::Cancel, Answer::Restore] {
        assert!(frozen
            .answer(&r.matter.uid, &stale.prompt.id, answer)
            .is_err());
    }
    drop(frozen);
    let view = briefing(&s).unwrap();
    assert_eq!(view["frozen"][0]["uid"], r.matter.uid);
    assert_eq!(view["frozen"][0]["calendar"], "personal");
    assert_eq!(view["frozen"][0]["frozen"], true);
    assert_eq!(view["waiting"].as_array().unwrap().len(), 1);
    assert!(view["user_action"].as_array().unwrap().is_empty());
    assert!(s.matters().unwrap()[0].question.is_none());
    assert_eq!(b.events.borrow().len(), 2);
    b.events.borrow_mut()[1].calendar = "school".into();
    assert!(intake(
        &mut open(),
        &fixture("reply", Some("first")),
        Kind::UserAction
    ));
    assert_eq!(s.matters().unwrap()[0].calendar, "school");
    let view = briefing(&s).unwrap();
    assert!(view.get("frozen").is_none());
    assert_eq!(view["user_action"][0]["uid"], r.matter.uid);
}

#[test]
fn an_unconfirmed_create_does_not_reserve_a_related_mail() {
    for parent in [Some("first"), None] {
        let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
        let mut first = fixture("first", None);
        first.envelope.subject = "Quote QTEN123456".into();
        let mut related = fixture("related", parent);
        if parent.is_none() {
            related.envelope.subject = first.envelope.subject.clone();
        }
        let mut run = session(&b, &s, "first", false);
        b.next_mutation
            .replace(Some(Ok(CalendarMutation::Unconfirmed { object_id: None })));
        let error = run
            .intake(
                &first,
                &verdict(&first, Kind::UserAction),
                "2026-11-25".parse().unwrap(),
                &[],
            )
            .unwrap_err();
        assert!(error.to_string().contains("unverified"));
        drop(run);
        assert!(intake(
            &mut session(&b, &s, "related", false),
            &related,
            Kind::UserAction
        ));
        assert_eq!(
            s.matters().unwrap()[0].matter.mails[0].key,
            related.envelope.key
        );
    }
}

#[test]
fn completed_card_parent_reopens_for_a_distinct_ask() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let old: Event = serde_json::from_value(json!({"id":"","uid":"stagecoach-mail-parent","recurring":false,"component":"todo","sequence":0,"calendar":"action","title":"Owner title","description":"Owner step","attendees":[],"busy":false})).unwrap();
    execute_in_set(&b, &s, Write::Create(old), Some("card")).unwrap();
    let mut completed = b.events.borrow()[0].clone();
    completed.status = Some("COMPLETED".into());
    completed.completed = Some("2026-11-25T09:00:00Z".into());
    execute_in_set(
        &b,
        &s,
        Write::Update {
            revision: completed.revision.clone().unwrap(),
            event: completed,
        },
        Some("phone"),
    )
    .unwrap();
    assert!(intake(
        &mut session(&b, &s, "reply", false),
        &fixture("new", Some("parent")),
        Kind::UserAction
    ));
    let r = &s.matters().unwrap()[0];
    assert_eq!(r.matter.state, State::Open);
    assert_eq!(r.details().next_step.as_deref(), Some("Owner step"));
    assert_eq!(b.events.borrow()[0].status.as_deref(), Some("NEEDS-ACTION"));
    assert_eq!(r.matter.mails.len(), 1);
}

#[test]
fn verified_update_keeps_later_asks_writable_and_phone_overrides_sticky() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "create", false);
    assert!(intake(&mut run, &fixture("first", None), Kind::UserAction));
    let day = "2026-11-25".parse().unwrap();
    let ask = |key, deadline: &str| {
        let m = fixture(key, Some("first"));
        let mut v = verdict(&m, Kind::UserAction);
        if let VerdictBody::Judged {
            next_step,
            deadline: due,
            ..
        } = &mut v.body
        {
            *next_step = key.into();
            *due = Some(deadline.into());
        }
        (m, v)
    };
    let (second, v) = ask("second", "2026-12-01");
    b.next_mutation
        .replace(Some(Ok(CalendarMutation::Unconfirmed { object_id: None })));
    assert!(run.intake(&second, &v, day, &[]).is_err());
    drop(run);
    let proposal = s
        .calendar_changes()
        .unwrap()
        .pop()
        .unwrap()
        .proposed
        .unwrap();
    let mut observed = proposal.event;
    observed.source = Some(proposal.source);
    observed.revision = Some("\"recovered\"".into());
    b.events.borrow_mut()[0] = observed;
    let mut run = session(&b, &s, "retry", false);
    assert!(run.intake(&second, &v, day, &[]).unwrap() == IntakeOutcome::Applied);
    let (third, v) = ask("third", "2026-12-02");
    assert!(run.intake(&third, &v, day, &[]).unwrap() == IntakeOutcome::Applied);
    drop(run);
    assert_eq!(
        matter::reference::body(b.events.borrow()[0].description.as_deref()),
        Some("third")
    );
    assert_eq!(
        b.events.borrow()[0].due,
        Some(EventTime::Date("2026-12-02".into()))
    );
    {
        let mut events = b.events.borrow_mut();
        events[0].revision = Some("\"phone\"".into());
        events[0].description = Some("phone".into());
        events[0].due = None;
    }
    let (fourth, v) = ask("fourth", "2026-12-03");
    assert!(
        session(&b, &s, "phone", false)
            .intake(&fourth, &v, day, &[])
            .unwrap()
            == IntakeOutcome::Applied
    );
    assert_eq!(b.events.borrow()[0].description.as_deref(), Some("phone"));
    assert_eq!(b.events.borrow()[0].due, None);
}

#[test]
fn incomplete_outside_lookup_withdraws_deletion_and_allows_independent_intake() {
    let (mut b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    b.calendars.push(Calendar {
        id: "personal".into(),
        name: "Personal".into(),
        timezone: None,
        components: None,
    });
    intake(
        &mut session(&b, &s, "create", false),
        &fixture("one", None),
        Kind::UserAction,
    );
    b.events.borrow_mut().clear();
    drop(session(&b, &s, "missing", false));
    let old = s.matters().unwrap().pop().unwrap();
    b.unavailable_todo_list = Some("personal".into());
    let mut run = session(&b, &s, "partial", false);
    assert!(run
        .plan
        .iter()
        .any(|line| line.contains("Location unresolved")));
    assert!(s.matters().unwrap()[0].question.is_none());
    for answer in [Answer::Cancel, Answer::Restore] {
        assert!(run
            .answer(
                &old.matter.uid,
                &old.question.as_ref().unwrap().prompt.id,
                answer
            )
            .is_err());
    }
    assert!(intake(
        &mut run,
        &fixture("unrelated", None),
        Kind::UserAction
    ));
    assert_eq!(b.events.borrow().len(), 1);
}

#[test]
fn outside_card_parent_defers_reply_until_original_returns() {
    let (mut b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    b.calendars.push(Calendar {
        id: "personal".into(),
        name: "Personal".into(),
        timezone: None,
        components: None,
    });
    let uid = "stagecoach-mail-parent";
    let old:Event = serde_json::from_value(json!({"id":"","uid":uid,"recurring":false,"sequence":0,"component":"todo","calendar":"action","title":"Card to-do","attendees":[],"busy":false})).unwrap();
    execute_in_set(&b, &s, Write::Create(old), Some("card")).unwrap();
    b.events.borrow_mut()[0].calendar = "personal".into();
    let reply = fixture("reply", Some("parent"));
    for incomplete in [false, true] {
        b.unavailable_todo_list = incomplete.then(|| "personal".into());
        let mut run = session(&b, &s, "reply", false);
        assert!(!intake(&mut run, &reply, Kind::UserAction));
        assert!(run.plan.last().unwrap().contains(if incomplete {
            "unresolved"
        } else {
            "personal"
        }));
        assert!(s.matters().unwrap().is_empty());
        assert_eq!(b.events.borrow().len(), 1);
    }
    b.unavailable_todo_list = None;
    b.events.borrow_mut()[0].calendar = "action".into();
    assert!(intake(
        &mut session(&b, &s, "returned", false),
        &reply,
        Kind::UserAction
    ));
    assert_eq!(b.events.borrow().len(), 1);
    assert_eq!(s.matters().unwrap()[0].todo_uid(), uid);
}

#[test]
fn failed_judgment_publication_preserves_the_pending_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state");
    let s = stagecoach_store::SqliteStore::open(&path).unwrap();
    let m = fixture("pending", None);
    let old = verdict(&m, Kind::Waiting);
    s.publish_matter_mail(&m, &old, "source").unwrap();
    let mut new = old.clone();
    new.body = VerdictBody::Unjudgeable {
        error: "invalid".into(),
        fail_count: 1,
        retry_after: 10,
    };
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_verdict BEFORE INSERT ON verdicts BEGIN SELECT RAISE(ABORT,'fixture rollback'); END").unwrap();
    assert!(s.publish_judgment(&new, None).is_err());
    assert_eq!(s.verdict(&old.key).unwrap().unwrap(), old);
    assert_eq!(s.matter_inputs().unwrap()[0].1, old);
}

#[test]
fn restore_retry_uses_a_fresh_conditional_create_and_keeps_both_receipts() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    intake(
        &mut session(&b, &s, "first", false),
        &fixture("first", None),
        Kind::UserAction,
    );
    b.events.borrow_mut().clear();
    let mut run = session(&b, &s, "restore", false);
    let record = s.matters().unwrap().pop().unwrap();
    let question = record.question.unwrap();
    b.next_mutation
        .replace(Some(Ok(CalendarMutation::Unconfirmed { object_id: None })));
    assert!(run
        .answer(&record.matter.uid, &question.prompt.id, Answer::Restore)
        .unwrap_err()
        .contains("unverified"));
    drop(run);
    session(&b, &s, "retry", false)
        .answer(&record.matter.uid, &question.prompt.id, Answer::Restore)
        .unwrap();
    let create_for = |set| {
        let mut attempts =
            s.changes(Some(set), "cli")
                .unwrap()
                .into_iter()
                .filter_map(|r| match r {
                    stagecoach_types::ChangeRecord::Calendar(c) if c.operation == "create" => {
                        Some(c)
                    }
                    _ => None,
                });
        let attempt = attempts.next().unwrap();
        assert!(attempts.next().is_none());
        attempt
    };
    let original = create_for("restore");
    let retry = create_for("retry");
    let uid = |change: &stagecoach_types::calendar::CalendarChange| {
        change.proposed.as_ref().unwrap().event.uid.clone()
    };
    assert_ne!(uid(&original), uid(&retry));
    assert!(matches!(
        original.mutation,
        Some(CalendarMutation::Unconfirmed { .. })
    ));
    assert_eq!(uid(&retry), b.events.borrow()[0].uid);
    assert!(matches!(
        retry.mutation,
        Some(CalendarMutation::Applied { .. })
    ));
    assert_eq!(s.matters().unwrap()[0].todo_uid(), b.events.borrow()[0].uid);
}

fn card_parent(b: &FakeCalendar, s: &SqliteStore, list: &str) {
    let event = serde_json::from_value(json!({
        "id": "", "uid": "stagecoach-mail-parent", "recurring": false, "sequence": 0,
        "component": "todo", "calendar": list, "title": "Original",
        "attendees": [], "busy": false
    }))
    .unwrap();
    execute_in_set(b, s, Write::Create(event), Some("card")).unwrap();
}

#[test]
fn missing_card_parent_is_replaced_after_one_census_and_one_outside_lookup() {
    let (mut b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    b.calendars.push(Calendar {
        id: "personal".into(),
        name: "Personal".into(),
        timezone: None,
        components: None,
    });
    card_parent(&b, &s, "action");
    b.events.borrow_mut().clear();
    b.todo_reads.borrow_mut().clear();
    let mut run = session(&b, &s, "reply", false);
    assert!(intake(
        &mut run,
        &fixture("reply", Some("parent")),
        Kind::UserAction
    ));
    assert_eq!(&*b.todo_reads.borrow(), &["action", "waiting", "personal"]);
    assert_eq!(b.events.borrow()[0].uid, "stagecoach-matter-reply");
}

#[test]
fn reply_adopts_card_parent_seen_in_the_absence_confirmation_read() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    intake(
        &mut session(&b, &s, "unrelated", false),
        &fixture("other", None),
        Kind::UserAction,
    );
    b.events.borrow_mut().clear();
    let uid = "stagecoach-mail-parent";
    card_parent(&b, &s, "waiting");
    b.after_todo_read.replace(Some(Box::new(|b| {
        b.events.borrow_mut()[0].calendar = "action".into();
    })));
    let mut run = session(&b, &s, "reply", false);
    assert!(intake(
        &mut run,
        &fixture("reply", Some("parent")),
        Kind::Reference
    ));
    assert_eq!(b.events.borrow().len(), 1);
    let records = s.matters().unwrap();
    let parent = records.iter().find(|r| r.todo_uid() == uid).unwrap();
    assert_eq!(parent.matter.mails[0].key.0, "reply");
    let other = records.iter().find(|r| r.todo_uid() != uid).unwrap();
    assert_eq!(other.question.as_ref().unwrap().prompt.text, DELETED);
}

#[test]
fn full_set_defers_before_checking_the_pending_create_in_preview_and_live() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mail = fixture("pending", None);
    let today = "2026-11-25".parse().unwrap();
    b.next_mutation.replace(Some(Ok(CalendarMutation::Queued {
        object_id: "queued.ics".into(),
    })));
    assert!(session(&b, &s, "original", false)
        .intake(&mail, &verdict(&mail, Kind::Waiting), today, &[])
        .unwrap_err()
        .to_string()
        .contains("original"));
    for n in 0..10 {
        assert!(intake(
            &mut session(&b, &s, "full", false),
            &fixture(&format!("other-{n}"), None),
            Kind::UserAction
        ));
    }
    let receipts = s.calendar_changes().unwrap();
    for dry in [true, false] {
        let mut run = session(&b, &s, "full", dry);
        assert_eq!(
            run.intake(&mail, &verdict(&mail, Kind::UserAction), today, &[])
                .unwrap(),
            IntakeOutcome::Capacity
        );
        assert!(run.plan.last().unwrap().contains("stays undoable"));
        assert_eq!(json!(s.calendar_changes().unwrap()), json!(receipts));
    }
}

#[test]
fn same_verified_parent_uid_in_two_listed_calendars_defers_the_reply() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    card_parent(&b, &s, "action");
    let mut copy = b.events.borrow()[0].clone();
    copy.calendar = "waiting".into();
    b.events.borrow_mut().push(copy);
    let before = b.events.borrow().clone();
    let receipts = s.calendar_changes().unwrap();
    let mut run = session(&b, &s, "reply", false);
    assert!(!intake(
        &mut run,
        &fixture("reply", Some("parent")),
        Kind::UserAction
    ));
    assert!(run.plan.last().unwrap().contains("Which copy"));
    assert!(s.matters().unwrap().is_empty());
    assert_eq!(*b.events.borrow(), before);
    assert_eq!(json!(s.calendar_changes().unwrap()), json!(receipts));
}

#[test]
fn removing_a_group_freezes_a_matter_even_when_its_calendar_did_not_change() {
    use stagecoach_matters::live::ListGroups;
    let (mut b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    b.calendars.push(Calendar {
        id: "school-id".into(),
        name: "School".into(),
        timezone: None,
        components: None,
    });
    let groups = ListGroups {
        action_lists: Some(vec!["action".into(), "School".into()]),
        waiting_lists: None,
    };
    assert!(intake(
        &mut session(&b, &s, "first", false),
        &fixture("first", None),
        Kind::UserAction
    ));
    b.events.borrow_mut()[0].calendar = "school-id".into();
    drop(
        Session::open(
            &b,
            &s,
            stagecoach_matters::live::ListScope {
                action: "action",
                waiting: "waiting",
                groups: &groups,
            },
            "included",
            false,
        )
        .unwrap(),
    );
    assert_eq!(
        briefing(&s).unwrap()["user_action"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    drop(session(&b, &s, "preview", true));
    assert!(briefing(&s).unwrap().get("frozen").is_none());
    drop(session(&b, &s, "removed", false));
    let view = briefing(&s).unwrap();
    assert_eq!(view["frozen"][0]["calendar"], "school-id");
    assert_eq!(view["user_action"], json!([]));
}

#[test]
fn interrupted_scope_change_keeps_the_previous_briefing_until_retry() {
    use stagecoach_matters::live::ListGroups;
    use stagecoach_store::SqliteStore;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let store = SqliteStore::open(&path).unwrap();
    let mut b = calendar();
    b.calendars.push(Calendar {
        id: "school".into(),
        name: "School".into(),
        timezone: None,
        components: None,
    });
    let mut run = Session::open(
        &b,
        &store,
        stagecoach_matters::live::ListScope {
            action: "action",
            waiting: "waiting",
            groups: &Default::default(),
        },
        "first",
        false,
    )
    .unwrap();
    assert!(intake(&mut run, &fixture("first", None), Kind::UserAction));
    drop(run);
    b.events.borrow_mut()[0].calendar = "school".into();
    drop(
        Session::open(
            &b,
            &store,
            stagecoach_matters::live::ListScope {
                action: "action",
                waiting: "waiting",
                groups: &Default::default(),
            },
            "outside",
            false,
        )
        .unwrap(),
    );
    let before = briefing(&store).unwrap();
    assert_eq!(before["frozen"][0]["calendar"], "school");
    b.events.borrow_mut()[0].title = "New school title".into();

    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER interrupt_scope BEFORE UPDATE ON settings
        WHEN NEW.key = 'matters.list_scope' BEGIN SELECT RAISE(ABORT, 'injected interruption'); END;").unwrap();
    let groups = ListGroups {
        action_lists: Some(vec!["action".into(), "School".into()]),
        waiting_lists: None,
    };
    let refresh = || {
        Session::open(
            &b,
            &store,
            stagecoach_matters::live::ListScope {
                action: "action",
                waiting: "waiting",
                groups: &groups,
            },
            "included",
            false,
        )
    };
    assert!(refresh().err().unwrap().contains("injected interruption"));
    assert_eq!(
        briefing(&SqliteStore::open_read_only(&path).unwrap()).unwrap(),
        before
    );

    db.execute_batch("DROP TRIGGER interrupt_scope").unwrap();
    drop(refresh().unwrap());
    let after = briefing(&store).unwrap();
    assert_eq!(after["user_action"][0]["title"], "New school title");
    assert!(after.get("frozen").is_none());
}

#[test]
fn a_reconciled_attendee_todo_remains_irreversible() {
    let calendar = calendar();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("calendar.db");
    let store = SqliteStore::open(&path).unwrap();
    let mut proposal = stagecoach_matters::live::mail_todo(
        "invited".into(),
        "action".into(),
        "Invited".into(),
        String::new(),
        None,
    );
    proposal.attendees.push(Attendee {
        address: "mailto:guest@example.test".into(),
        status: None,
    });
    calendar
        .next_mutation
        .replace(Some(Ok(CalendarMutation::Queued {
            object_id: "invite.ics".into(),
        })));
    let receipt = stagecoach_journal::calendar::execute_locked(
        &calendar,
        &OpLockGuard::acquire(&store).unwrap(),
        Write::Create(proposal),
        stagecoach_journal::calendar::WriteIntent::Confirmed {
            set_id: "invitation",
        },
    )
    .unwrap();
    let snapshot = receipt.proposed.unwrap();
    let mut observed = snapshot.event;
    observed.id = "invite.ics".into();
    observed.revision = Some("verified".into());
    observed.source = Some(snapshot.source);
    calendar.events.borrow_mut().push(observed);
    drop(session(&calendar, &store, "census", false));
    let reconciled = store.calendar_change(receipt.id).unwrap().unwrap();
    assert!(matches!(
        reconciled.mutation,
        Some(CalendarMutation::Applied { .. })
    ));
    assert!(
        reconciled.undo.is_none(),
        "an invitation cannot be unsent by undo"
    );
    drop(store);

    let reopened = SqliteStore::open_read_only(&path).unwrap();
    assert!(reopened
        .calendar_change(receipt.id)
        .unwrap()
        .unwrap()
        .undo
        .is_none());
    assert!(reopened.calendar_changes().unwrap()[0].undo.is_none());
    assert!(
        matches!(reopened.changes(Some("invitation"), "owner").unwrap().as_slice(),
        [ChangeRecord::Calendar(change)] if change.undo.is_none())
    );
}

#[test]
fn completion_resolves_duplicate_uids_from_one_read_of_each_configured_list() {
    use stagecoach_matters::live::{completion_target, mail_todo, ListGroups};
    let backend = calendar();
    let store = SqliteStore::in_memory().unwrap();
    let mut active = mail_todo(
        "step".into(),
        "waiting".into(),
        "Waiting".into(),
        String::new(),
        None,
    );
    active.id = "live.ics".into();
    active.revision = Some("current".into());
    let mut retired = active.clone();
    retired.calendar = "action".into();
    retired.id = "retired.ics".into();
    retired.status = Some("CANCELLED".into());
    backend.events.borrow_mut().extend([retired, active]);
    let target = completion_target(
        "step",
        &backend,
        &OpLockGuard::acquire(&store).unwrap(),
        &ListGroups::default(),
        Some("action"),
        Some("waiting"),
    )
    .unwrap();
    assert_eq!(
        (target.id.as_str(), target.revision.as_deref()),
        ("live.ics", Some("current"))
    );
    assert_eq!(&*backend.todo_reads.borrow(), &["action", "waiting"]);
}

#[test]
fn recovery_of_an_unknown_create_waits_for_a_complete_census() {
    let mut calendar = calendar();
    let store = SqliteStore::in_memory().unwrap();
    let todo = stagecoach_matters::live::mail_todo(
        "ambiguous".into(),
        "action".into(),
        "Follow up".into(),
        String::new(),
        None,
    );
    calendar
        .next_mutation
        .replace(Some(Ok(CalendarMutation::Unconfirmed { object_id: None })));
    let receipt = execute_in_set(&calendar, &store, Write::Create(todo), Some("original")).unwrap();
    let proposal = receipt.proposed.unwrap();
    let mut observed = proposal.event;
    observed.revision = Some("server".into());
    observed.id = "visible.ics".into();
    observed.source = Some(proposal.source);
    calendar.events.borrow_mut().push(observed);
    calendar.unreadable_todos.push("unreadable.ics".into());
    drop(session(&calendar, &store, "scan", false));
    assert!(matches!(
        store.calendar_change(receipt.id).unwrap().unwrap().mutation,
        Some(CalendarMutation::Unconfirmed { .. })
    ));
    calendar.unreadable_todos.clear();
    drop(session(&calendar, &store, "scan", false));
    assert!(matches!(
        store.calendar_change(receipt.id).unwrap().unwrap().mutation,
        Some(CalendarMutation::Applied { .. })
    ));
}

#[test]
fn recovery_of_an_update_requires_the_original_resource_id() {
    let calendar = calendar();
    let store = SqliteStore::in_memory().unwrap();
    let todo = stagecoach_matters::live::mail_todo(
        "edited".into(),
        "action".into(),
        "Follow up".into(),
        String::new(),
        None,
    );
    execute_in_set(&calendar, &store, Write::Create(todo), Some("original")).unwrap();
    let mut updated = calendar.events.borrow()[0].clone();
    let original_id = updated.id.clone();
    let revision = updated.revision.clone().unwrap();
    updated.title = "Updated".into();
    calendar
        .next_mutation
        .replace(Some(Ok(CalendarMutation::Unconfirmed { object_id: None })));
    let receipt = execute_in_set(
        &calendar,
        &store,
        Write::Update {
            event: updated,
            revision,
        },
        Some("edit"),
    )
    .unwrap();
    let proposal = receipt.proposed.unwrap();
    let mut observed = proposal.event;
    observed.id = "replacement.ics".into();
    observed.revision = Some("server".into());
    observed.source = Some(proposal.source);
    *calendar.events.borrow_mut() = vec![observed];
    drop(session(&calendar, &store, "scan", false));
    assert!(matches!(
        store.calendar_change(receipt.id).unwrap().unwrap().mutation,
        Some(CalendarMutation::Unconfirmed { .. })
    ));
    calendar.events.borrow_mut()[0].id = original_id;
    drop(session(&calendar, &store, "scan", false));
    assert!(matches!(
        store.calendar_change(receipt.id).unwrap().unwrap().mutation,
        Some(CalendarMutation::Applied { .. })
    ));
}

#[test]
fn rejected_mail_history_leaves_room_for_a_follow_up_in_the_same_set() {
    let (calendar, store) = (calendar(), SqliteStore::in_memory().unwrap());
    for n in 0..SET_CAPACITY {
        store
            .record_rejected(stagecoach_types::MoveIntent {
                key: &MailKey(format!("refused-{n}")),
                from: INBOX,
                to: ARCHIVE,
                via: "fixture",
                at: 1,
                set_id: Some("mixed"),
                label: None,
            })
            .unwrap();
    }
    let mail = fixture("follow-up", None);
    assert!(intake(
        &mut session(&calendar, &store, "mixed", false),
        &mail,
        Kind::UserAction
    ));
    assert_eq!(store.matters().unwrap().len(), 1);
    assert_eq!(store.calendar_changes().unwrap().len(), 2);
}

#[test]
fn v2_sent_reply_receipt_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("v2");
    let store = SqliteStore::open(&dest).unwrap();
    let calendar = calendar();
    let mut run = session(&calendar, &store, "first", false);
    intake(&mut run, &fixture("original", None), Kind::UserAction);
    let mut reply = fixture("sent", Some("original"));
    reply.envelope.at.folder = "Sent".into();
    let mail = FakeMail::new([reply]);
    run.apply_sent(
        stagecoach_matters::live::read_sent(&store, &mail, false)
            .unwrap()
            .0,
    )
    .unwrap();
    drop(run);
    let record = store.matters().unwrap().pop().unwrap();
    let reader = SqliteStore::open_read_only(&dest).unwrap();
    assert!(reader
        .has_sent_receipt(&record.matter.uid, &MailKey("sent".into()))
        .unwrap());
    assert!(record.question.is_some());
}

#[test]
fn footer_recovers_phone_replacement_in_reads_actions_and_persisted_census() {
    use stagecoach_matters::live::{calendar_projection, completion_target};
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    intake(
        &mut session(&b, &s, "create", false),
        &fixture("identity", None),
        Kind::UserAction,
    );
    let original = s.matters().unwrap().pop().unwrap();
    let reference = matter::reference::token(&original.matter.uid);
    {
        let mut events = b.events.borrow_mut();
        let todo = &mut events[0];
        assert_eq!(
            matter::reference::read(todo.description.as_deref()),
            Some(reference.as_str())
        );
        todo.uid = "phone-new-uid".into();
        todo.id = "phone-new-resource".into();
        todo.calendar = "waiting".into();
        todo.title = "My rewritten title".into();
        todo.description = Some(
            matter::reference::attach(Some("My private notes\n"), &original.matter.uid).unwrap(),
        );
        todo.revision = Some("phone-new-revision".into());
    }
    let view =
        calendar_projection(&b, &s, &Default::default(), Some(("action", "waiting"))).unwrap();
    let projected = &view.records[&("waiting".into(), "phone-new-uid".into())];
    assert_eq!(projected.record.matter.uid, original.matter.uid);
    assert_eq!(
        projected
            .live_details(&b.events.borrow()[0])
            .next_step
            .as_deref(),
        Some("My private notes\n")
    );
    let guard = OpLockGuard::acquire(&s).unwrap();
    let target = completion_target(
        &original.matter.uid,
        &b,
        &guard,
        &Default::default(),
        Some("action"),
        Some("waiting"),
    )
    .unwrap();
    assert_eq!(target.id, "phone-new-resource");
    drop(guard);
    let run = session(&b, &s, "recover", false);
    assert!(run.plan.iter().any(|p| p.contains("Recovered matter")));
    drop(run);
    let recovered = s.matters().unwrap().pop().unwrap();
    assert_eq!(recovered.todo_uid(), "phone-new-uid");
    assert_eq!(recovered.matter.uid, original.matter.uid);
    assert_eq!(recovered.matter.kind, matter::MatterKind::Waiting);
    assert!(recovered.cache.owner_description);
    assert_eq!(recovered.matter.mails, original.matter.mails);
    assert_eq!(
        b.events.borrow().len(),
        1,
        "rebind never creates a replacement"
    );
}

#[test]
fn duplicate_footer_and_incomplete_census_do_not_rebind_or_overwrite() {
    use stagecoach_matters::live::completion_target;
    let (mut b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    intake(
        &mut session(&b, &s, "create", false),
        &fixture("identity", None),
        Kind::UserAction,
    );
    let original = s.matters().unwrap().pop().unwrap();
    let mut copy = b.events.borrow()[0].clone();
    copy.uid = "copy".into();
    copy.id = "copy.ics".into();
    b.events.borrow_mut().push(copy);
    let run = session(&b, &s, "duplicates", false);
    assert!(run
        .plan
        .iter()
        .any(|p| p.contains("ambiguous Stagecoach-ID")));
    drop(run);
    let view = stagecoach_matters::live::calendar_projection(
        &b,
        &s,
        &Default::default(),
        Some(("action", "waiting")),
    )
    .unwrap();
    assert!(view.binding_conflicts.contains_key(&original.matter.uid));
    let guard = OpLockGuard::acquire(&s).unwrap();
    assert!(completion_target(
        &original.matter.uid,
        &b,
        &guard,
        &Default::default(),
        Some("action"),
        Some("waiting")
    )
    .is_err());
    drop(guard);
    b.events.borrow_mut().remove(0);
    b.unreadable_todos.push("unreadable.ics".into());
    let run = session(&b, &s, "partial", false);
    assert!(run.plan.iter().any(|p| p.contains("all to-do lists")));
    drop(run);
    assert_eq!(s.matters().unwrap()[0].todo_uid(), original.todo_uid());
    assert!(s.matters().unwrap()[0].question.is_none());
    b.unreadable_todos.clear();
    drop(session(&b, &s, "complete", false));
    assert_eq!(s.matters().unwrap()[0].todo_uid(), "copy");
}

#[test]
fn phone_removing_footer_keeps_binding_and_transfer_preserves_notes_and_reference() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    intake(
        &mut session(&b, &s, "create", false),
        &fixture("identity", None),
        Kind::UserAction,
    );
    b.events.borrow_mut()[0].description = Some("Owner text\n".into());
    let mut run = session(&b, &s, "phone", false);
    assert!(intake(
        &mut run,
        &fixture("reply", Some("identity")),
        Kind::Waiting
    ));
    let record = s.matters().unwrap().pop().unwrap();
    run.answer(
        &record.matter.uid,
        &record.question.unwrap().prompt.id,
        Answer::Wait,
    )
    .unwrap();
    let todos = b.todos("waiting").unwrap().todos;
    assert_eq!(todos.len(), 1);
    assert_eq!(
        matter::reference::body(todos[0].description.as_deref()),
        Some("Owner text\n")
    );
    assert_eq!(
        matter::reference::read(todos[0].description.as_deref()),
        Some(matter::reference::token(&record.matter.uid).as_str())
    );
}

#[test]
fn missing_mail_never_cancels_an_unresolved_or_frozen_todo() {
    for frozen in [false, true] {
        let (mut b, s) = (calendar(), SqliteStore::in_memory().unwrap());
        intake(
            &mut session(&b, &s, "create", false),
            &fixture("first", None),
            Kind::UserAction,
        );
        if frozen {
            b.calendars.push(Calendar {
                id: "outside".into(),
                name: "outside".into(),
                timezone: None,
                components: None,
            });
            b.events.borrow_mut()[0].calendar = "outside".into();
        } else {
            b.events.borrow_mut().clear();
            b.unreadable_todos.push("unreadable".into());
        }
        session(&b, &s, "mailbox", false)
            .reconcile_mail_locations(|_| panic!("unresolved and frozen bindings must be skipped"))
            .unwrap();
        assert_eq!(s.matters().unwrap()[0].matter.state, State::Open);
        assert!(s.changes(Some("mailbox"), "cli").unwrap().is_empty());
    }
}

#[test]
fn one_surviving_link_keeps_the_open_matter_and_updates_its_mail_references() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "create", false);
    intake(&mut run, &fixture("first", None), Kind::UserAction);
    intake(&mut run, &fixture("second", Some("first")), Kind::Reference);
    drop(run);
    let first_revision = b.events.borrow()[0].revision.clone();
    session(&b, &s, "check", false)
        .reconcile_mail_locations(|key| Ok((key.0 == "second").then(|| "Archive".to_owned())))
        .unwrap();
    let record = &s.matters().unwrap()[0];
    assert_eq!(record.matter.state, State::Open);
    assert_eq!(record.cache.mails[0].folder, None);
    assert_eq!(record.cache.mails[1].folder.as_deref(), Some("Archive"));
    assert_eq!(b.events.borrow()[0].revision, first_revision);
}
