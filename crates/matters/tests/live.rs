use serde_json::json;
use stagecoach_caldav::testing::FakeCalendar;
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
fn session<'a>(b: &'a FakeCalendar, s: &'a SqliteStore, set: &str, dry: bool) -> Session<'a> {
    scoped(b, s, &Default::default(), set, dry)
}
/// A live or preview session over `action`/`waiting` plus the configured group lists.
fn scoped<'a>(
    b: &'a FakeCalendar,
    s: &'a SqliteStore,
    groups: &stagecoach_matters::live::ListGroups,
    set: &str,
    dry: bool,
) -> Session<'a> {
    try_scoped(b, s, groups, set, dry).unwrap()
}
fn try_scoped<'a>(
    b: &'a FakeCalendar,
    s: &'a SqliteStore,
    groups: &stagecoach_matters::live::ListGroups,
    set: &str,
    dry: bool,
) -> Result<Session<'a>, String> {
    Session::open(
        b,
        s,
        stagecoach_matters::live::ListScope {
            action: "action",
            waiting: "waiting",
            groups,
        },
        set,
        dry,
    )
}
/// A message already in Sent, as the Sent scan hands it to the session.
fn sent_mail(key: &str, parent: &str) -> Message {
    let mut m = fixture(key, Some(parent));
    m.envelope.at.folder = "Sent".into();
    m
}
/// Write a script that stands in for an external binary.
fn executable(dir: &std::path::Path, name: &str, source: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, source).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path
}
/// Poll until `ready` holds; the deadline turns a lost wakeup into a failure, not a hang.
fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(4),
            "timed out waiting for {what}"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
/// Block until another process waits on the flock of `path`, as `/proc/locks` reports it.
fn wait_for_lock_waiter(path: &std::path::Path) {
    use std::os::unix::fs::MetadataExt;
    let inode = std::fs::metadata(path).unwrap().ino();
    wait_for("a second connection queued on the lock", || {
        std::fs::read_to_string("/proc/locks")
            .unwrap()
            .lines()
            .any(|line| line.contains("-> ") && line.contains(&format!(":{inode} ")))
    });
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
/// A preview plans only, and a closed set accepts nothing further: neither writes anywhere.
#[test]
fn dry_run_and_closed_set_sessions_leave_every_store_untouched() {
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
    drop(run);
    let mut run = session(&b, &s, "one", false);
    intake(&mut run, &fixture("one", None), Kind::UserAction);
    s.close_set("one", "cli", 0).unwrap();
    assert!(run.apply_sent(vec![sent_mail("sent", "one")]).is_err());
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
    edited.source = Some(stagecoach_caldav::source::render(&edited, None).unwrap());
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
    event.source = Some(stagecoach_caldav::source::render(&event, None).unwrap());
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
    let mut sent = sent_mail("sent", "unknown");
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
fn single_run_takes_more_than_ten_matters_without_capacity_deferral() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mut run = session(&b, &s, "full", false);
    for k in 0..11 {
        assert!(intake(
            &mut run,
            &fixture(&format!("m{k}"), None),
            Kind::UserAction
        ));
    }
    drop(run);
    assert_eq!(s.changes(Some("full"), "owner").unwrap().len(), 22);
    assert_eq!(s.matters().unwrap().len(), 11);
}

/// A phone edit that races a step update defers the list move without copying the card, and
/// after a restart the update is planned again while the phone's own text stays.
#[test]
fn phone_revision_conflict_defers_without_a_copy_and_replans_after_restart() {
    for (kind, list) in [(Kind::Waiting, "waiting"), (Kind::UserAction, "action")] {
        let b = calendar();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let s = SqliteStore::open(&path).unwrap();
        assert!(intake(
            &mut session(&b, &s, "first", false),
            &fixture("first", None),
            kind
        ));
        let m = fixture("reply", Some("first"));
        let mut v = verdict(&m, Kind::UserAction);
        if let VerdictBody::Judged { next_step, .. } = &mut v.body {
            *next_step = "changed request".into();
        }
        let today = "2026-11-26".parse().unwrap();
        let mut run = session(&b, &s, "conflict", false);
        b.events.borrow_mut()[0].description = Some("phone step".into());
        b.events.borrow_mut()[0].revision = Some("phone revision".into());
        assert!(run.intake(&m, &v, today, &[]).unwrap() != IntakeOutcome::Applied);
        assert_eq!(b.events.borrow().len(), 1);
        assert_eq!(b.events.borrow()[0].calendar, list);
        assert_eq!(s.matters().unwrap()[0].cache.mails.len(), 1);
        assert!(intake(&mut run, &fixture("other", None), Kind::UserAction));
        drop(run);
        drop(s);
        let s = SqliteStore::open(&path).unwrap();
        let mut run = session(&b, &s, "later", false);
        assert!(run.intake(&m, &v, today, &[]).unwrap() == IntakeOutcome::Applied);
        assert_eq!(
            b.events.borrow()[0].description.as_deref(),
            Some("phone step")
        );
        assert_eq!(s.matters().unwrap()[0].matter.mails.len(), 2);
    }
}

/// A card to-do from before matters is adopted by its mail only while it is listed exactly
/// once in scope, keeping its identity and the owner's text; a completed card reopens for a
/// distinct ask.
#[test]
fn card_parents_are_adopted_once_they_are_listed_once_and_reopen_for_a_new_ask() {
    struct Case {
        name: &'static str,
        set: &'static str,
        /// (uid, list, step) of each pre-matter card to-do.
        cards: &'static [(&'static str, &'static str, &'static str)],
        /// The phone moved this card: (index, list, resource id).
        moved: Option<(usize, &'static str, &'static str)>,
        completed: bool,
        /// A second reference that makes the parent ambiguous before it is dropped.
        ambiguous: Option<&'static str>,
        /// The mail that arrives: (key, parent).
        mail: (&'static str, Option<&'static str>),
        /// The original mail, linked after the reply.
        original: Option<&'static str>,
        /// The adopted (uid, calendar, step).
        adopted: (&'static str, &'static str, &'static str),
        events: usize,
        mails: usize,
        owner_changes: Option<usize>,
        status: Option<&'static str>,
    }
    for case in [
        Case {
            name: "legacy card todo",
            set: "new",
            cards: &[("stagecoach-mail-first", "waiting", "Leave this note")],
            moved: None,
            completed: false,
            ambiguous: None,
            mail: ("first", None),
            original: None,
            adopted: ("stagecoach-mail-first", "waiting", "Leave this note"),
            events: 1,
            mails: 1,
            owner_changes: Some(1),
            status: None,
        },
        Case {
            name: "phone-moved card",
            set: "sync",
            cards: &[
                ("stagecoach-mail-first", "waiting", "Owner step"),
                ("stagecoach-mail-second", "waiting", "Owner step"),
            ],
            moved: Some((0, "action", "phone.ics")),
            completed: false,
            ambiguous: Some("second"),
            mail: ("reply", Some("first")),
            original: Some("first"),
            adopted: ("stagecoach-mail-first", "action", "Owner step"),
            events: 2,
            mails: 2,
            owner_changes: None,
            status: None,
        },
        Case {
            name: "completed card",
            set: "reply",
            cards: &[("stagecoach-mail-parent", "action", "Owner step")],
            moved: None,
            completed: true,
            ambiguous: None,
            mail: ("new", Some("parent")),
            original: None,
            adopted: ("stagecoach-mail-parent", "action", "Owner step"),
            events: 1,
            mails: 1,
            owner_changes: None,
            status: Some("NEEDS-ACTION"),
        },
    ] {
        let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
        for (uid, list, step) in case.cards {
            let todo: Event = serde_json::from_value(json!({"id":"","uid":uid,"recurring":false,"sequence":0,"component":"todo","calendar":list,"title":"Owner title","description":step,"attendees":[],"busy":false})).unwrap();
            execute_in_set(&b, &s, Write::Create(todo), Some("card")).unwrap();
        }
        if let Some((index, list, id)) = case.moved {
            let mut moved = b.events.borrow_mut()[index].clone();
            moved.calendar = list.into();
            moved.id = id.into();
            b.events.borrow_mut()[index] = moved;
        }
        if case.completed {
            let mut done = b.events.borrow()[0].clone();
            done.status = Some("COMPLETED".into());
            done.completed = Some("2026-11-25T09:00:00Z".into());
            execute_in_set(
                &b,
                &s,
                Write::Update {
                    revision: done.revision.clone().unwrap(),
                    event: done,
                },
                Some("phone"),
            )
            .unwrap();
        }
        let mut run = session(&b, &s, case.set, false);
        let mut mail = fixture(case.mail.0, case.mail.1);
        let v = verdict(&mail, Kind::UserAction);
        if let Some(other) = case.ambiguous {
            mail.references.push(MailKey(other.into()));
            assert!(
                run.intake(&mail, &v, "2026-11-25".parse().unwrap(), &[])
                    .unwrap()
                    != IntakeOutcome::Applied,
                "{}",
                case.name
            );
            mail.references.clear();
            assert!(intake(&mut run, &mail, Kind::UserAction), "{}", case.name);
            assert!(
                intake(
                    &mut run,
                    &fixture(case.original.unwrap(), None),
                    Kind::UserAction
                ),
                "{}",
                case.name
            );
        } else {
            assert!(intake(&mut run, &mail, Kind::UserAction), "{}", case.name);
        }
        let r = s.matters().unwrap().pop().unwrap();
        assert_eq!(r.matter.uid, case.adopted.0, "{}", case.name);
        assert_eq!(r.calendar, case.adopted.1, "{}", case.name);
        assert_eq!(
            r.details().next_step.as_deref(),
            Some(case.adopted.2),
            "{}",
            case.name
        );
        assert_eq!(r.matter.state, State::Open, "{}", case.name);
        assert_eq!(r.cache.mails.len(), case.mails, "{}", case.name);
        assert_eq!(b.events.borrow().len(), case.events, "{}", case.name);
        if let Some(status) = case.status {
            assert_eq!(
                b.events.borrow()[0].status.as_deref(),
                Some(status),
                "{}",
                case.name
            );
        }
        if let Some(count) = case.owner_changes {
            assert_eq!(
                s.changes(Some(case.set), "owner").unwrap().len(),
                count,
                "{}",
                case.name
            );
        }
    }
}

/// Every delivery goes through one process contract: search by label, add with the owner's
/// importance, then supersede the previous outcome or link the decision. A failed run is
/// retried and a closed matter stays closed, a space change reuses the id added before the
/// failure, and an answer links the memory the search found.
#[test]
fn memory_delivery_retries_and_supersedes_or_links_through_the_nmem_process() {
    struct Script {
        log: &'static str,
        check: &'static str,
        search: &'static str,
        unit_type: &'static str,
        /// The add reply, as a quoted Python literal.
        added: &'static str,
        third: (&'static str, &'static str),
        fail_first_supersede: bool,
    }
    type Plan<'a> = (
        &'a str,
        bool,
        Option<(&'a str, Option<&'a str>)>,
        &'a str,
        &'a [(&'a str, bool)],
        &'a str,
        Option<usize>,
        &'a str,
        Option<&'a str>,
        Script,
    );
    let plans: Vec<Plan> = vec![
        (
            "retry keeps the closed state and supersedes the previous outcome",
            false,
            Some(("older", None)),
            "fixture",
            &[("three", false), ("four", false)],
            "",
            Some(3),
            "newer",
            Some("fixture"),
            Script {
                log: "json.dumps(a)",
                check: r#"assert a[-2:] == ["--space", "fixture"]"#,
                search: r#"[{"id":"older","labels":[a[3]]}]"#,
                unit_type: "event",
                added: r#"'{"id":"newer"}'"#,
                third: ("a[2:5]", r#"["supersede","older","newer"]"#),
                fail_first_supersede: false,
            },
        ),
        (
            "an answer links the decision to the memory found by search",
            true,
            None,
            "fixture",
            &[("deliver", false)],
            "search\nadd\nlink\n",
            None,
            "decision-id",
            Some("fixture"),
            Script {
                log: "a[2]",
                check: "",
                search: r#"[{"id":"unrelated","labels":["other"]},{"id":"source","labels":[a[3]]}]"#,
                unit_type: "decision",
                added: r#"'{"id":"decision-id"}'"#,
                third: ("a[2:6]", r#"["link","add","decision-id","source"]"#),
                fail_first_supersede: false,
            },
        ),
        (
            "a space change with a partial failure reuses the added id",
            false,
            Some(("other-space-id", Some("old-space"))),
            "new-space",
            &[("one", true), ("two", false)],
            "search\nadd\nsupersede\nsearch\nsupersede\n",
            None,
            "made",
            Some("new-space"),
            Script {
                log: "a[2]",
                check: r#"assert a[-1] == "new-space""#,
                search: r#"[{"id":"local","labels":[a[3]]}]"#,
                unit_type: "event",
                added: r#"'{"id":"made"}'"#,
                third: ("a[2:5]", r#"["supersede","local","made"]"#),
                fail_first_supersede: true,
            },
        ),
    ];
    for (name, decision, previous, space, runs, log, lines, pointer, mem_space, script) in plans {
        let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
        let mut run = session(&b, &s, "one", false);
        intake(&mut run, &fixture("first", None), Kind::UserAction);
        if decision {
            intake(&mut run, &fixture("reply", Some("first")), Kind::Waiting);
            let r = s.matters().unwrap().pop().unwrap();
            run.answer(
                &r.matter.uid,
                &r.question.unwrap().prompt.id,
                Answer::KeepOpen,
            )
            .unwrap();
        } else {
            b.events.borrow_mut()[0].status = Some("COMPLETED".into());
        }
        drop(run);
        let dir = tempfile::tempdir().unwrap();
        let config = stagecoach_matters::mem::Config {
            nmem: Some(dir.path().join("nmem")),
            space: space.into(),
        };
        if let Some((pointer, prior_space)) = previous {
            // Without the binary the delivery fails; the closed state and outcome survive.
            assert!(
                session(&b, &s, "two", false).memories(&config).is_err(),
                "{name}"
            );
            let mut record = s.matters().unwrap().pop().unwrap();
            assert_eq!(record.matter.state, State::Done, "{name}");
            assert!(!record.cache.outcomes.is_empty(), "{name}");
            record.mem_pointer = Some(pointer.into());
            record.cache.mem_space = prior_space.map(String::from);
            s.save_matter(&record).unwrap();
        }
        executable(
            dir.path(),
            "nmem",
            &format!(
                r#"#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
a = sys.argv[1:]
assert a[:2] == ["--json", "m"] and os.environ["NMEM_AGENT_ID"] == "stagecoach"
with Path(__file__).with_suffix(".log").open("a") as f:
    print({log}, file=f)
{check}
if a[2] == "search":
    print(json.dumps({{"memories": {search}}}))
elif a[2] == "add":
    assert a[a.index("--importance") + 1] == "0.6" and a[a.index("--unit-type") + 1] == "{unit_type}"
    print({added})
else:
    assert {third} == {third_expected}
    if {fail_first} and Path(__file__).with_suffix(".log").read_text().count("supersede") == 1:
        sys.exit(1)
    print("{{}}")
"#,
                log = script.log,
                check = script.check,
                search = script.search,
                unit_type = script.unit_type,
                added = script.added,
                third = script.third.0,
                third_expected = script.third.1,
                fail_first = if script.fail_first_supersede {
                    "True"
                } else {
                    "False"
                },
            ),
        );
        for (set, fails) in runs {
            let outcome = session(&b, &s, set, false).memories(&config);
            assert_eq!(
                outcome.is_err(),
                *fails,
                "{name} {set}: {:?}",
                outcome.as_ref().err()
            );
        }
        let written = std::fs::read_to_string(dir.path().join("nmem.log")).unwrap();
        if let Some(lines) = lines {
            assert_eq!(written.lines().count(), lines, "{name}");
        }
        if !log.is_empty() {
            assert_eq!(written, log, "{name}");
        }
        let r = s.matters().unwrap().pop().unwrap();
        assert_eq!(r.mem_pointer.as_deref(), Some(pointer), "{name}");
        assert_eq!(r.cache.mem_space.as_deref(), mem_space, "{name}");
    }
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
        let mut run = session(&b, &s, "one", false);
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
        let mut next = session(&b, &s, "next", false);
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
        let renamed = |set: &str| {
            Session::open(
                &b,
                &s,
                stagecoach_matters::live::ListScope {
                    action: "new",
                    waiting: "waiting",
                    groups: &Default::default(),
                },
                set,
                false,
            )
            .unwrap()
        };
        let mut run = renamed("next");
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
            let mut back = renamed("back");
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

/// The wait question is withdrawn by a newer ask or by a phone edit of the step: either answer
/// is refused before and after a refresh, no waiting copy remains, and the action to-do carries
/// the new step.
#[test]
fn stale_wait_questions_are_refused_after_a_new_ask_or_a_phone_edit() {
    for (cause, step) in [
        ("newer ask", "Send the payment receipt"),
        ("phone edit", "Sign NEW contract"),
    ] {
        let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
        let mut run = session(&b, &s, "ask", false);
        intake(&mut run, &fixture("one", None), Kind::UserAction);
        intake(&mut run, &fixture("two", Some("one")), Kind::Waiting);
        let r = s.matters().unwrap().pop().unwrap();
        let q = r.question.unwrap();
        if cause == "newer ask" {
            let mut later = fixture("later", Some("one"));
            later.envelope.date = "2026-11-26T09:00:00Z".into();
            let mut new_ask = verdict(&later, Kind::UserAction);
            if let VerdictBody::Judged { next_step, .. } = &mut new_ask.body {
                *next_step = step.into();
            }
            run.intake(&later, &new_ask, "2026-11-26".parse().unwrap(), &[])
                .unwrap();
        } else {
            b.events.borrow_mut()[0].description = Some(step.into());
            b.events.borrow_mut()[0].revision = Some("phone".into());
        }
        for answer in [Answer::KeepOpen, Answer::Wait] {
            assert!(
                run.answer(&r.matter.uid, &q.prompt.id, answer).is_err(),
                "{cause}"
            );
        }
        drop(run);
        let mut run = session(&b, &s, "refresh", false);
        assert!(s.matters().unwrap()[0].question.is_none(), "{cause}");
        for answer in [Answer::KeepOpen, Answer::Wait] {
            assert!(
                run.answer(&r.matter.uid, &q.prompt.id, answer).is_err(),
                "{cause}"
            );
        }
        assert_eq!(
            matter::reference::body(b.events.borrow()[0].description.as_deref()),
            Some(step),
            "{cause}"
        );
        assert!(b.todos("waiting").unwrap().todos.is_empty(), "{cause}");
        assert_eq!(b.todos("action").unwrap().todos.len(), 1, "{cause}");
    }
}

#[test]
fn preview_matches_live_plan_and_preserved_phone_fields() {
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
        0
    );
}

#[test]
fn failed_sent_reads_retry_and_successful_headers_are_read_once() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let bad = sent_mail("1", "first");
    let mail = FakeMail::new([
        bad.clone(),
        sent_mail("2", "first"),
        sent_mail("3", "later"),
    ]);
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
fn stalled_memory_process_times_out_outside_the_operation_lock() {
    use std::time::{Duration, Instant};
    let b = calendar();
    let dir = tempfile::tempdir().unwrap();
    let s = stagecoach_store::SqliteStore::open(dir.path().join("state")).unwrap();
    let mut run = session(&b, &s, "first", false);
    intake(&mut run, &fixture("first", None), Kind::UserAction);
    drop(run);
    b.events.borrow_mut()[0].status = Some("COMPLETED".into());
    let bin = executable(
        dir.path(),
        "nmem",
        r#"#!/usr/bin/env python3
from pathlib import Path
import fcntl,time
d=Path(__file__).parent
with (d/"state.lock").open("r+") as lock:
 fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
 (d/"acquired").touch()
time.sleep(60)
"#,
    );
    let config = stagecoach_matters::mem::Config {
        nmem: Some(bin),
        space: "test".into(),
    };
    let start = Instant::now();
    let run = session(&b, &s, "mem", false);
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
    let mut run = session(&b, &s, "mixed", false);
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
    let mail = FakeMail::new((0..70).map(|i| sent_mail(&format!("k{i:02}"), "first")));
    let mut run = session(&b, &s, "first", false);
    run.apply_sent(
        stagecoach_matters::live::read_sent(&s, &mail, false)
            .unwrap()
            .0,
    )
    .unwrap();
    assert_eq!(mail.read_calls().len(), 60);
    drop(run);
    let mut backdated = sent_mail("late", "first");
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

/// A queued create keeps its mail bound to the first destination: a later run to another
/// list repeats the original refusal instead of resubmitting, in preview and live, and a
/// full set defers before it even checks that pending create.
#[test]
fn pending_create_blocks_the_same_mail_in_a_new_destination_before_or_after_capacity() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let mail = fixture("pending", None);
    let today = "2026-11-25".parse().unwrap();
    let judge =
        |kind, set, dry| session(&b, &s, set, dry).intake(&mail, &verdict(&mail, kind), today, &[]);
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
    // Sets have no artificial 20-row capacity ceiling: creating 12 matters in one set succeeds.
    for n in 0..12 {
        assert!(intake(
            &mut session(&b, &s, "full", false),
            &fixture(&format!("other-{n}"), None),
            Kind::UserAction
        ));
    }
    assert_eq!(s.matters().unwrap().len(), 12);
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
        assert!(intake(&mut run, &m, Kind::UserAction));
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
    assert_eq!(s.changes(Some("original"), "cli").unwrap().len(), 1);
    assert_eq!(s.changes(Some("later"), "cli").unwrap().len(), 2);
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
        let old = sent_mail("sent", "initial");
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
    let m = sent_mail("sent", "one");
    let mail = FakeMail::new([m]);
    let mut run = session(&b, &s, "intake", false);
    intake(&mut run, &fixture("one", None), Kind::UserAction);
    drop(run);
    let mut run = session(&b, &s, "sent", false);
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
        session(&b, &s, "next", false)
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

/// Undo during the memory search withdraws the delivered outcome once the search resumes, and
/// undo after delivery survives a failed final commit: either way the restart converges on the
/// withdrawal and an empty queue.
#[test]
fn undo_around_a_memory_delivery_is_superseded_after_restart() {
    for (name, undo_during_search) in [
        ("undo during the search", true),
        ("undo across a failed final commit", false),
    ] {
        memory_undo(undo_during_search, name);
    }
}

fn memory_undo(undo_during_search: bool, name: &str) {
    use std::{fs, thread};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let s = stagecoach_store::SqliteStore::open(&path).unwrap();
    let b = calendar();
    let mut run = session(&b, &s, "intake", false);
    intake(&mut run, &fixture("one", None), Kind::UserAction);
    intake(&mut run, &fixture("wait", Some("one")), Kind::Waiting);
    let r = s.matters().unwrap().pop().unwrap();
    drop(run);
    let mut run = session(&b, &s, "answer", false);
    run.answer(
        &r.matter.uid,
        &r.question.unwrap().prompt.id,
        Answer::KeepOpen,
    )
    .unwrap();
    drop(run);
    let receipt = s.calendar_changes().unwrap().pop().unwrap();
    let script = executable(
        dir.path(),
        "nmem",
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
    );
    let config = stagecoach_matters::mem::Config {
        nmem: Some(script),
        space: "fixture".into(),
    };
    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let client = stagecoach_store::SqliteStore::open(&path).unwrap();
            stagecoach_matters::live::flush_memories(&client, &config).unwrap();
        });
        wait_for("the memory search", || {
            dir.path().join("searching").exists()
        });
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
    assert_eq!(withdrawal, format!("withdrawn-{original}"), "{name}");
    assert_eq!(
        s.matters().unwrap()[0].mem_pointer.as_deref(),
        Some(withdrawal),
        "{name}"
    );
    assert!(s.matter_deliveries().unwrap().is_empty(), "{name}");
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
        let mut run = session(&b, &store, "first", false);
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
        let mut run = session(&b, &store, "next", false);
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
    let conflict = sent_mail("S", "B");
    let other = sent_mail("independent", "C");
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
    drop(run);
    let mut run = session(&b, &s, "answer", false);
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
    use std::fs;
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
        let binary = executable(
            dir.path(),
            "nmem",
            r#"#!/bin/sh
case "$3" in
search) printf '{"memories":[{"id":"closed","labels":["%s"]}]}' "$4";;
add) printf '{"id":"withdrawal"}';;
supersede) echo "$4 $5" > "$0.log"; echo '{}';;
esac
"#,
        );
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
    use std::{fs, thread};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state");
    let store = SqliteStore::open(&db).unwrap();
    let b = calendar();
    let mut run = session(&b, &store, "one", false);
    intake(&mut run, &fixture("one", None), Kind::UserAction);
    drop(run);
    b.events.borrow_mut()[0].status = Some("COMPLETED".into());
    drop(session(&b, &store, "observe", false));
    let binary = executable(
        dir.path(),
        "nmem",
        r#"#!/bin/sh
echo "$3" >> "$0.log"
case "$3" in
search) while [ ! -f "$0.resume" ]; do sleep .01; done
printf '{"memories":[{"id":"previous","labels":["%s"]}]}' "$4";;
add) echo '{"id":"finished"}';;
supersede) echo '{}';;
esac
"#,
    );
    let config = stagecoach_matters::mem::Config {
        nmem: Some(binary.clone()),
        space: "test".into(),
    };
    let flush = || {
        let client = SqliteStore::open(&db).unwrap();
        stagecoach_matters::live::flush_memories(&client, &config).unwrap();
    };
    thread::scope(|scope| {
        // The first connection holds the delivery lock while its search waits for `resume`.
        let first = scope.spawn(flush);
        wait_for("the first search", || binary.with_extension("log").exists());
        let second = scope.spawn(flush);
        // Deterministic overlap: the second connection is queued on that lock in the kernel
        // before the first search is allowed to finish.
        wait_for_lock_waiter(&db.with_extension("mem.lock"));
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
    let open = || scoped(&b, &s, &groups, "run", false);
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

/// Where the card parent is decides what a reply does: a parent missing from every list is
/// replaced after one census and one outside lookup; a parent outside the configured lists
/// defers the reply until it returns, whether that list can be read or not; two listed copies
/// defer; and a parent that appears in the confirmation read is adopted, not replaced.
#[test]
fn card_parent_location_decides_between_replacing_adopting_and_deferring() {
    for location in [
        "missing",
        "outside",
        "outside, list unreadable",
        "listed twice",
        "appears during the confirmation read",
    ] {
        let (mut b, s) = (calendar(), SqliteStore::in_memory().unwrap());
        let uid = "stagecoach-mail-parent";
        let reply = fixture("reply", Some("parent"));
        let mut kind = Kind::UserAction;
        if location.starts_with("outside") || location == "missing" {
            b.calendars.push(Calendar {
                id: "personal".into(),
                name: "Personal".into(),
                timezone: None,
                components: None,
            });
        }
        match location {
            "missing" => {
                card_parent(&b, &s, "action");
                b.events.borrow_mut().clear();
                b.todo_reads.borrow_mut().clear();
            }
            "outside" | "outside, list unreadable" => {
                card_parent(&b, &s, "action");
                b.events.borrow_mut()[0].calendar = "personal".into();
                if location == "outside, list unreadable" {
                    b.unavailable_todo_list = Some("personal".into());
                }
            }
            "listed twice" => {
                card_parent(&b, &s, "action");
                let mut copy = b.events.borrow()[0].clone();
                copy.calendar = "waiting".into();
                b.events.borrow_mut().push(copy);
            }
            _ => {
                intake(
                    &mut session(&b, &s, "unrelated", false),
                    &fixture("other", None),
                    Kind::UserAction,
                );
                b.events.borrow_mut().clear();
                card_parent(&b, &s, "waiting");
                b.after_todo_read.replace(Some(Box::new(|b| {
                    b.events.borrow_mut()[0].calendar = "action".into();
                })));
                kind = Kind::Reference;
            }
        }
        let before = b.events.borrow().clone();
        let receipts = json!(s.calendar_changes().unwrap());
        let mut run = session(&b, &s, "reply", false);
        let applied = intake(&mut run, &reply, kind);
        let records = s.matters().unwrap();
        match location {
            "missing" => {
                assert!(applied);
                assert_eq!(&*b.todo_reads.borrow(), &["action", "waiting", "personal"]);
                assert_eq!(b.events.borrow()[0].uid, "stagecoach-matter-reply");
            }
            "outside" | "outside, list unreadable" => {
                assert!(!applied);
                assert!(run.plan.last().unwrap().contains(if location == "outside" {
                    "personal"
                } else {
                    "unresolved"
                }));
                assert!(records.is_empty());
                assert_eq!(b.events.borrow().len(), 1);
                // Back in scope, the same reply adopts the original card.
                drop(run);
                b.unavailable_todo_list = None;
                b.events.borrow_mut()[0].calendar = "action".into();
                assert!(intake(
                    &mut session(&b, &s, "returned", false),
                    &reply,
                    kind
                ));
                assert_eq!(b.events.borrow().len(), 1);
                assert_eq!(s.matters().unwrap()[0].todo_uid(), uid);
            }
            "listed twice" => {
                assert!(!applied);
                assert!(run.plan.last().unwrap().contains("Which copy"));
                assert!(records.is_empty());
                assert_eq!(*b.events.borrow(), before);
                assert_eq!(json!(s.calendar_changes().unwrap()), receipts);
            }
            _ => {
                assert!(applied);
                assert_eq!(b.events.borrow().len(), 1);
                let parent = records.iter().find(|r| r.todo_uid() == uid).unwrap();
                assert_eq!(parent.matter.mails[0].key.0, "reply");
                let other = records.iter().find(|r| r.todo_uid() != uid).unwrap();
                assert_eq!(other.question.as_ref().unwrap().prompt.text, DELETED);
            }
        }
    }
}

#[test]
fn failed_judgment_publication_preserves_the_pending_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state");
    let s = stagecoach_store::SqliteStore::open(&path).unwrap();
    let m = fixture("pending", None);
    let old = verdict(&m, Kind::Waiting);
    s.publish_matter_mail(&m, &old).unwrap();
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

/// A scope change freezes matters that leave it and releases those that return, even when the
/// calendar id never changed; a preview publishes nothing, and an interrupted refresh keeps
/// the previous briefing until it is retried.
#[test]
fn scope_changes_freeze_and_release_matters_atomically() {
    use stagecoach_matters::live::ListGroups;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let store = SqliteStore::open(&path).unwrap();
    let mut b = calendar();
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
    let mut run = session(&b, &store, "first", false);
    assert!(intake(&mut run, &fixture("first", None), Kind::UserAction));
    drop(run);
    b.events.borrow_mut()[0].calendar = "school-id".into();
    drop(scoped(&b, &store, &groups, "included", false));
    assert_eq!(
        briefing(&store).unwrap()["user_action"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    drop(session(&b, &store, "preview", true));
    assert!(briefing(&store).unwrap().get("frozen").is_none());
    drop(session(&b, &store, "removed", false));
    let frozen = briefing(&store).unwrap();
    assert_eq!(frozen["frozen"][0]["calendar"], "school-id");
    assert_eq!(frozen["user_action"], json!([]));

    b.events.borrow_mut()[0].title = "New school title".into();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER interrupt_scope BEFORE UPDATE ON settings
        WHEN NEW.key = 'matters.list_scope' BEGIN SELECT RAISE(ABORT, 'injected interruption'); END;").unwrap();
    let refresh = || try_scoped(&b, &store, &groups, "included", false);
    assert!(refresh().err().unwrap().contains("injected interruption"));
    assert_eq!(
        briefing(&SqliteStore::open_read_only(&path).unwrap()).unwrap(),
        frozen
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

/// Recovery of an unconfirmed create needs a complete census, and of an unconfirmed update the
/// original resource id; until then the receipt stays unconfirmed.
#[test]
fn recovery_waits_for_a_complete_census_and_the_original_resource_id() {
    for (operation, uid) in [("create", "ambiguous"), ("update", "edited")] {
        let mut calendar = calendar();
        let store = SqliteStore::in_memory().unwrap();
        let todo = stagecoach_matters::live::mail_todo(
            uid.into(),
            "action".into(),
            "Follow up".into(),
            String::new(),
            None,
        );
        let mut original_id = String::new();
        let receipt = if operation == "create" {
            calendar
                .next_mutation
                .replace(Some(Ok(CalendarMutation::Unconfirmed { object_id: None })));
            execute_in_set(&calendar, &store, Write::Create(todo), Some("original")).unwrap()
        } else {
            execute_in_set(&calendar, &store, Write::Create(todo), Some("original")).unwrap();
            let mut updated = calendar.events.borrow()[0].clone();
            original_id = updated.id.clone();
            let revision = updated.revision.clone().unwrap();
            updated.title = "Updated".into();
            calendar
                .next_mutation
                .replace(Some(Ok(CalendarMutation::Unconfirmed { object_id: None })));
            execute_in_set(
                &calendar,
                &store,
                Write::Update {
                    event: updated,
                    revision,
                },
                Some("edit"),
            )
            .unwrap()
        };
        let proposal = receipt.proposed.unwrap();
        let mut observed = proposal.event;
        observed.revision = Some("server".into());
        observed.id = if operation == "create" {
            "visible.ics"
        } else {
            "replacement.ics"
        }
        .into();
        observed.source = Some(proposal.source);
        if operation == "create" {
            // A census that cannot read every todo cannot confirm the create.
            calendar.events.borrow_mut().push(observed);
            calendar.unreadable_todos.push("unreadable.ics".into());
        } else {
            // The same content under another resource id cannot verify the update.
            *calendar.events.borrow_mut() = vec![observed];
        }
        drop(session(&calendar, &store, "scan", false));
        assert!(
            matches!(
                store.calendar_change(receipt.id).unwrap().unwrap().mutation,
                Some(CalendarMutation::Unconfirmed { .. })
            ),
            "{operation}"
        );
        if operation == "create" {
            calendar.unreadable_todos.clear();
        } else {
            calendar.events.borrow_mut()[0].id = original_id;
        }
        drop(session(&calendar, &store, "scan", false));
        assert!(
            matches!(
                store.calendar_change(receipt.id).unwrap().unwrap().mutation,
                Some(CalendarMutation::Applied { .. })
            ),
            "{operation}"
        );
    }
}

#[test]
fn rejected_mail_history_leaves_room_for_a_follow_up_in_the_same_set() {
    let (calendar, store) = (calendar(), SqliteStore::in_memory().unwrap());
    for n in 0..25 {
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
    let reply = sent_mail("sent", "original");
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

/// The mailbox reconciliation skips bindings it cannot resolve and matters frozen outside the
/// lists, cancelling nothing; with one surviving link it keeps the matter open and records
/// where that mail is without touching the calendar.
#[test]
fn mail_reconciliation_skips_unresolved_bindings_and_tracks_a_surviving_link() {
    for unresolved in ["unreadable list", "frozen outside", "one link left"] {
        let (mut b, s) = (calendar(), SqliteStore::in_memory().unwrap());
        let mut run = session(&b, &s, "create", false);
        intake(&mut run, &fixture("first", None), Kind::UserAction);
        if unresolved == "one link left" {
            intake(&mut run, &fixture("second", Some("first")), Kind::Reference);
        }
        drop(run);
        match unresolved {
            "frozen outside" => {
                b.calendars.push(Calendar {
                    id: "outside".into(),
                    name: "outside".into(),
                    timezone: None,
                    components: None,
                });
                b.events.borrow_mut()[0].calendar = "outside".into();
            }
            "unreadable list" => {
                b.events.borrow_mut().clear();
                b.unreadable_todos.push("unreadable".into());
            }
            _ => {}
        }
        let revision = b.events.borrow().first().map(|e| e.revision.clone());
        let set = if unresolved == "one link left" {
            "check"
        } else {
            "mailbox"
        };
        session(&b, &s, set, false)
            .reconcile_mail_locations(|key| match unresolved {
                "one link left" => Ok((key.0 == "second").then(|| "Archive".to_owned())),
                _ => panic!("unresolved and frozen bindings must be skipped"),
            })
            .unwrap();
        let record = &s.matters().unwrap()[0];
        assert_eq!(record.matter.state, State::Open, "{unresolved}");
        if unresolved == "one link left" {
            assert_eq!(record.cache.mails[0].folder, None);
            assert_eq!(record.cache.mails[1].folder.as_deref(), Some("Archive"));
            assert_eq!(b.events.borrow()[0].revision, revision.unwrap());
        } else {
            assert!(
                s.changes(Some(set), "cli").unwrap().is_empty(),
                "{unresolved}"
            );
        }
    }
}

type ReadBatchResponder = Box<dyn Fn(&[Location]) -> Vec<Result<Message, BackendError>>>;

struct SentReadBackend {
    envelopes: Vec<Envelope>,
    unreadable_envelopes: usize,
    read_calls: std::cell::Cell<usize>,
    read_batch_calls: std::cell::Cell<usize>,
    batch_locations: std::cell::RefCell<Vec<Vec<Location>>>,
    responder: ReadBatchResponder,
}

impl MailBackend for SentReadBackend {
    fn save_draft(&self, _: &MailComposition) -> Result<SavedDraft, BackendError> {
        unimplemented!()
    }
    fn delete_draft(&self, _: &SavedDraft) -> Result<(), BackendError> {
        unimplemented!()
    }
    fn send(&self, _: &MailComposition) -> Result<(), BackendError> {
        unimplemented!()
    }
    fn list(&self, _: &str, _: usize) -> Result<Vec<Envelope>, BackendError> {
        unimplemented!()
    }
    fn recent_sent(&self, limit: usize) -> Result<(Vec<Envelope>, usize), BackendError> {
        Ok((
            self.envelopes.iter().take(limit).cloned().collect(),
            self.unreadable_envelopes,
        ))
    }
    fn read(&self, _: &Location) -> Result<Message, BackendError> {
        self.read_calls.set(self.read_calls.get() + 1);
        panic!("read_sent should use read_batch, not sequential read");
    }
    fn read_batch(&self, locations: &[Location]) -> Vec<Result<Message, BackendError>> {
        self.read_batch_calls.set(self.read_batch_calls.get() + 1);
        self.batch_locations.borrow_mut().push(locations.to_vec());
        (self.responder)(locations)
    }
    fn find(&self, _: &str, _: &MailKey) -> Result<Option<Location>, BackendError> {
        unimplemented!()
    }
    fn move_mail(&self, _: &Location, _: &str) -> Result<(), BackendError> {
        unimplemented!()
    }
    fn folders(&self) -> Result<Vec<String>, BackendError> {
        unimplemented!()
    }
    fn search(&self, _: &str, _: &str, _: usize) -> Result<Vec<Envelope>, BackendError> {
        unimplemented!()
    }
}

#[test]
fn read_sent_batches_misses_preserves_order_and_skips_dry_writes() {
    let make_sent = |key: &str| {
        let mut msg = sent_mail(key, "root");
        msg.body_text = format!("private body {key}");
        msg.attachments.push(Attachment {
            filename: "secret.txt".into(),
            content_type: "text/plain".into(),
            text: Some("secret".into()),
        });
        msg
    };
    // 35 messages newest-first from recent_sent: s34 down to s0.
    let messages: Vec<Message> = (0..35).rev().map(|i| make_sent(&format!("s{i}"))).collect();
    let envelopes: Vec<Envelope> = messages.iter().map(|m| m.envelope.clone()).collect();
    let by_loc: std::collections::HashMap<(String, String), Message> = messages
        .iter()
        .map(|m| {
            (
                (m.envelope.at.folder.clone(), m.envelope.at.id.clone()),
                m.clone(),
            )
        })
        .collect();

    let store = SqliteStore::in_memory().unwrap();
    // Pre-cache s1 and s20 (already stripped), leaving 33 misses -> waves [16, 16, 1].
    for key in ["s1", "s20"] {
        store.cache_sent_header(&sent_mail(key, "root")).unwrap();
    }
    let backend = SentReadBackend {
        envelopes,
        unreadable_envelopes: 0,
        read_calls: std::cell::Cell::new(0),
        read_batch_calls: std::cell::Cell::new(0),
        batch_locations: std::cell::RefCell::new(Vec::new()),
        responder: Box::new(move |locs| {
            locs.iter()
                .map(|at| {
                    Ok(by_loc
                        .get(&(at.folder.clone(), at.id.clone()))
                        .unwrap()
                        .clone())
                })
                .collect()
        }),
    };

    let (headers, unreadable) =
        stagecoach_matters::live::read_sent(&store, &backend, false).unwrap();
    assert_eq!(unreadable, 0);
    let expected_keys: Vec<String> = (0..35).map(|i| format!("s{i}")).collect();
    let keys: Vec<String> = headers.iter().map(|m| m.envelope.key.0.clone()).collect();
    assert_eq!(keys, expected_keys);
    assert!(headers
        .iter()
        .all(|m| m.body_text.is_empty() && m.attachments.is_empty()));
    assert_eq!(backend.read_calls.get(), 0);
    assert_eq!(backend.read_batch_calls.get(), 3);
    let wave_sizes: Vec<usize> = backend
        .batch_locations
        .borrow()
        .iter()
        .map(Vec::len)
        .collect();
    assert_eq!(wave_sizes, vec![16, 16, 1]);
    let requested_ids: Vec<String> = backend
        .batch_locations
        .borrow()
        .iter()
        .flatten()
        .map(|loc| loc.id.clone())
        .collect();
    let expected_misses: Vec<String> = (0..35)
        .filter(|&i| i != 1 && i != 20)
        .map(|i| format!("s{i}"))
        .collect();
    assert_eq!(requested_ids, expected_misses);

    // Second pass hits cache for all 35 and avoids read_batch.
    let (cached_headers, unreadable) =
        stagecoach_matters::live::read_sent(&store, &backend, false).unwrap();
    assert_eq!(unreadable, 0);
    assert_eq!(cached_headers, headers);
    assert_eq!(backend.read_batch_calls.get(), 3);

    // Dry run fetches via read_batch waves and strips bodies/attachments without caching.
    let dry_store = SqliteStore::in_memory().unwrap();
    let (dry_headers, unreadable) =
        stagecoach_matters::live::read_sent(&dry_store, &backend, true).unwrap();
    assert_eq!(unreadable, 0);
    let dry_keys: Vec<String> = dry_headers
        .iter()
        .map(|m| m.envelope.key.0.clone())
        .collect();
    assert_eq!(dry_keys, expected_keys);
    assert!(dry_headers
        .iter()
        .all(|m| m.body_text.is_empty() && m.attachments.is_empty()));
    for key in &expected_keys {
        assert!(dry_store
            .sent_header(&MailKey(key.clone()))
            .unwrap()
            .is_none());
    }
}

#[test]
fn read_sent_handles_mixed_unreadable_service_and_short_batch_errors() {
    let envelopes: Vec<Envelope> = ["m3", "m2", "m1", "m0"]
        .into_iter()
        .map(|k| sent_mail(k, "root").envelope)
        .collect();

    // Mixed readable, non-service error, key mismatch, and location mismatch.
    let store = SqliteStore::in_memory().unwrap();
    let mixed_backend = SentReadBackend {
        envelopes: envelopes.clone(),
        unreadable_envelopes: 1,
        read_calls: std::cell::Cell::new(0),
        read_batch_calls: std::cell::Cell::new(0),
        batch_locations: std::cell::RefCell::new(Vec::new()),
        responder: Box::new(|_| {
            let mut wrong_key = sent_mail("m2", "root");
            wrong_key.envelope.key = MailKey("other".into());
            let mut wrong_loc = sent_mail("m3", "root");
            wrong_loc.envelope.at.id = "other".into();
            vec![
                Ok(sent_mail("m0", "root")),
                Err(BackendError::Other("corrupt mime".into())),
                Ok(wrong_key),
                Ok(wrong_loc),
            ]
        }),
    };
    let (headers, unreadable) =
        stagecoach_matters::live::read_sent(&store, &mixed_backend, false).unwrap();
    assert_eq!(headers.len(), 1);
    assert_eq!(headers[0].envelope.key, MailKey("m0".into()));
    assert_eq!(unreadable, 4);
    assert!(store.sent_header(&MailKey("m0".into())).unwrap().is_some());

    // Service error in wave 2 stops before wave 3, flushes wave 1 and earlier validated headers
    // from wave 2 when !dry, and caches nothing when dry.
    let multi_wave_envelopes: Vec<Envelope> = (0..35)
        .rev()
        .map(|i| sent_mail(&format!("m{i}"), "root").envelope)
        .collect();
    let service_backend = SentReadBackend {
        envelopes: multi_wave_envelopes,
        unreadable_envelopes: 0,
        read_calls: std::cell::Cell::new(0),
        read_batch_calls: std::cell::Cell::new(0),
        batch_locations: std::cell::RefCell::new(Vec::new()),
        responder: Box::new(|locs| {
            locs.iter()
                .map(|loc| match loc.id.as_str() {
                    "m17" => Err(BackendError::Other("parse".into())),
                    "m18" => Err(BackendError::Service("imap timeout".into())),
                    id => Ok(sent_mail(id, "root")),
                })
                .collect()
        }),
    };
    let live_store = SqliteStore::in_memory().unwrap();
    let err =
        stagecoach_matters::live::read_sent(&live_store, &service_backend, false).unwrap_err();
    assert_eq!(err, "imap timeout");
    assert_eq!(service_backend.read_batch_calls.get(), 2);
    let wave_sizes: Vec<usize> = service_backend
        .batch_locations
        .borrow()
        .iter()
        .map(Vec::len)
        .collect();
    assert_eq!(wave_sizes, vec![16, 16]);
    for i in 0..=16 {
        assert!(
            live_store
                .sent_header(&MailKey(format!("m{i}")))
                .unwrap()
                .is_some(),
            "expected m{i} to be cached"
        );
    }
    for key in ["m17", "m18", "m19", "m32"] {
        assert!(
            live_store
                .sent_header(&MailKey(key.into()))
                .unwrap()
                .is_none(),
            "expected {key} not to be cached"
        );
    }

    let dry_store = SqliteStore::in_memory().unwrap();
    let err = stagecoach_matters::live::read_sent(&dry_store, &service_backend, true).unwrap_err();
    assert_eq!(err, "imap timeout");
    assert_eq!(service_backend.read_batch_calls.get(), 4);
    for key in ["m0", "m15", "m16"] {
        assert!(dry_store
            .sent_header(&MailKey(key.into()))
            .unwrap()
            .is_none());
    }

    // Mismatched read_batch result length returns an error without caching.
    let short_backend = SentReadBackend {
        envelopes,
        unreadable_envelopes: 0,
        read_calls: std::cell::Cell::new(0),
        read_batch_calls: std::cell::Cell::new(0),
        batch_locations: std::cell::RefCell::new(Vec::new()),
        responder: Box::new(|_| vec![Ok(sent_mail("m0", "root"))]),
    };
    let short_store = SqliteStore::in_memory().unwrap();
    let err = stagecoach_matters::live::read_sent(&short_store, &short_backend, false).unwrap_err();
    assert!(err.contains("incomplete mail read batch"), "got {err}");
    assert!(short_store
        .sent_header(&MailKey("m0".into()))
        .unwrap()
        .is_none());
}

#[test]
fn indexed_session_updates_related_domains_on_cancel_and_reopen() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());

    // Create two matters on separate domains: one will be cancelled, one completed then reopened.
    let mut m_cancel = fixture("cancel-root", None);
    m_cancel.envelope.from_addr = "alice@cancel.example.test".into();
    m_cancel.envelope.subject = "Cancel me".into();

    let mut m_reopen = fixture("reopen-root", None);
    m_reopen.envelope.from_addr = "bob@reopen.example.test".into();
    m_reopen.envelope.subject = "Reopen me".into();

    {
        let mut run = session(&b, &s, "seed", false);
        assert!(intake(&mut run, &m_cancel, Kind::UserAction));
        assert!(intake(&mut run, &m_reopen, Kind::UserAction));
    }

    // Mark m_reopen COMPLETED on the calendar so the next session sees it as State::Done.
    for event in b.events.borrow_mut().iter_mut() {
        if event.title == "Reopen me" {
            event.status = Some("COMPLETED".into());
        }
    }

    let mut run = session(&b, &s, "live", false);

    // Cancel m_cancel via mail absence reconciliation in this session.
    run.reconcile_mail_locations(|key| {
        if key.0 == "cancel-root" {
            Ok(None)
        } else {
            Ok(Some("Inbox".into()))
        }
    })
    .unwrap();

    // New email from cancel.example.test should NOT see the cancelled matter in Possibly related.
    let mut probe_cancel = fixture("cancel-probe", None);
    probe_cancel.envelope.from_addr = "carol@cancel.example.test".into();
    probe_cancel.envelope.subject = "Fresh cancel domain".into();
    assert!(intake(&mut run, &probe_cancel, Kind::UserAction));
    let cancel_probe_event = b
        .events
        .borrow()
        .iter()
        .find(|e| e.title == "Fresh cancel domain")
        .cloned()
        .unwrap();
    assert!(
        !cancel_probe_event
            .description
            .as_deref()
            .unwrap_or("")
            .contains("Cancel me"),
        "cancelled matter should be removed from open_by_domain: {:?}",
        cancel_probe_event.description
    );

    // New email from reopen.example.test before reopen should NOT see the Done matter.
    let mut probe_before = fixture("reopen-probe-before", None);
    probe_before.envelope.from_addr = "dave@reopen.example.test".into();
    probe_before.envelope.subject = "Before reopen".into();
    assert!(intake(&mut run, &probe_before, Kind::UserAction));
    let before_event = b
        .events
        .borrow()
        .iter()
        .find(|e| e.title == "Before reopen")
        .cloned()
        .unwrap();
    assert!(
        !before_event
            .description
            .as_deref()
            .unwrap_or("")
            .contains("Reopen me"),
        "done matter should not be in open_by_domain before reopen: {:?}",
        before_event.description
    );

    // Reopen m_reopen in the same session via a newer UserAction reply.
    let mut reply_reopen = fixture("reopen-reply", Some("reopen-root"));
    reply_reopen.envelope.from_addr = "bob@reopen.example.test".into();
    reply_reopen.envelope.date = "2026-11-26T10:00:00Z".into();
    assert!(intake(&mut run, &reply_reopen, Kind::UserAction));

    // Subsequent email from reopen.example.test in the same session MUST see "Reopen me".
    let mut probe_after = fixture("reopen-probe-after", None);
    probe_after.envelope.from_addr = "erin@reopen.example.test".into();
    probe_after.envelope.subject = "After reopen".into();
    assert!(intake(&mut run, &probe_after, Kind::UserAction));
    let after_event = b
        .events
        .borrow()
        .iter()
        .find(|e| e.title == "After reopen")
        .cloned()
        .unwrap();
    assert!(
        after_event
            .description
            .as_deref()
            .unwrap_or("")
            .contains("Reopen me"),
        "reopened matter should be added to open_by_domain: {:?}",
        after_event.description
    );
}

#[test]
#[ignore = "manual batch intake micro-benchmark"]
fn batch_intake_scales_with_hundreds_of_matters_and_create_receipts() {
    let (b, s) = (calendar(), SqliteStore::in_memory().unwrap());
    let existing = 300usize;
    let incoming = 150usize;

    {
        let mut seed = session(&b, &s, "seed-batch", false);
        for i in 0..existing {
            let mut m = fixture(&format!("seed-{i:04}@example.test"), None);
            m.envelope.from_addr = format!("sender-{:02}@d{:02}.example.test", i, i % 25);
            m.envelope.subject = format!("Seed matter {i:04}");
            assert!(intake(&mut seed, &m, Kind::UserAction));
        }
    }

    assert_eq!(s.matters().unwrap().len(), existing);
    assert_eq!(
        s.calendar_changes()
            .unwrap()
            .iter()
            .filter(|c| c.operation == "create")
            .count(),
        existing
    );

    let start = std::time::Instant::now();
    let mut run = session(&b, &s, "bench-batch", false);
    for i in 0..incoming {
        let m = match i % 3 {
            // Link reply to an existing matter
            0 => {
                let mut r = fixture(
                    &format!("reply-{i:04}@example.test"),
                    Some(&format!("seed-{:04}@example.test", i % existing)),
                );
                r.envelope.date = "2026-11-26T10:00:00Z".into();
                r
            }
            // Duplicate of an already linked mail
            1 => fixture(&format!("seed-{:04}@example.test", i % existing), None),
            // New matter on a shared domain
            _ => {
                let mut n = fixture(&format!("fresh-{i:04}@example.test"), None);
                n.envelope.from_addr = format!("new-{i:04}@d{:02}.example.test", i % 25);
                n.envelope.subject = format!("Fresh matter {i:04}");
                n
            }
        };
        assert!(intake(&mut run, &m, Kind::UserAction));
    }
    let elapsed = start.elapsed();
    drop(run);

    let created = (0..incoming).filter(|i| i % 3 == 2).count();
    assert_eq!(s.matters().unwrap().len(), existing + created);
    eprintln!(
        "batch_intake_scales_with_hundreds_of_matters_and_create_receipts: {existing} existing + {incoming} incoming in {elapsed:?}"
    );
}

#[test]
fn observe_delta_follows_a_recovered_binding_without_a_census() {
    use stagecoach_matters::live::{new_record, observe_delta};
    use stagecoach_types::matter::MatterKind;
    // No calendar is needed: a delta reads one record and its receipts.
    let s = SqliteStore::in_memory().unwrap();
    let item = |uid: &str, calendar: &str, status: Option<&str>| -> Event {
        serde_json::from_value(json!({
            "id": "step.ics", "uid": uid, "recurring": false, "sequence": 0,
            "component": "todo", "calendar": calendar, "title": "Pay",
            "description": "Owner step", "attendees": [], "busy": false,
            "status": status, "revision": "\"1\""
        }))
        .unwrap()
    };
    // matter-1 keeps its own uid while its to-do was replaced by Stagecoach-ID: the
    // binding lives only in the cached snapshot. step-9 is also a matter uid of its own,
    // bound to a different to-do; neither may be confused for the other.
    let mut record = new_record(
        item("step-9", "action", None),
        MatterKind::UserAction,
        vec![],
    );
    record.matter.uid = "matter-1".into();
    let mut namesake = new_record(item("other-1", "action", None), MatterKind::Waiting, vec![]);
    namesake.matter.uid = "step-9".into();
    s.publish_matter_census(
        &[record, namesake],
        &["action".into(), "waiting".into()].into(),
    )
    .unwrap();

    // Out of scope, or bound to nothing: nothing is read or written.
    assert!(
        observe_delta(&s, item("step-9", "elsewhere", Some("COMPLETED")), None)
            .unwrap()
            .is_empty()
    );
    assert!(
        observe_delta(&s, item("nobody", "action", Some("COMPLETED")), None)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        s.matter("matter-1").unwrap().unwrap().matter.state,
        State::Open
    );
    assert_eq!(
        s.matter("step-9").unwrap().unwrap().matter.state,
        State::Open
    );

    // The phone completed the to-do matter-1 is bound to.
    let keys = observe_delta(
        &s,
        {
            let mut done = item("step-9", "action", Some("COMPLETED"));
            done.revision = Some("\"2\"".into());
            done
        },
        Some("\"1\""),
    )
    .unwrap();
    assert!(keys.is_empty(), "no mail is linked yet");
    let updated = s.matter("matter-1").unwrap().unwrap();
    assert_eq!(updated.matter.state, State::Done);
    assert_eq!(
        updated.cache.todo.as_ref().unwrap().revision.as_deref(),
        Some("\"2\"")
    );
    assert_eq!(updated.matter.uid, "matter-1");
    assert_eq!(
        s.matter("step-9").unwrap().unwrap().matter.state,
        State::Open
    );
    assert_eq!(s.matter("step-9").unwrap().unwrap().todo_uid(), "other-1");
}

fn wal_commit_count(db_path: &std::path::Path) -> usize {
    let mut wal_os = db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let Ok(bytes) = std::fs::read(wal_os) else {
        return 0;
    };
    if bytes.len() < 32 {
        return 0;
    }
    let page_size = u32::from_be_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if page_size == 0 {
        return 0;
    }
    let header_salt = &bytes[16..24];
    let frame_size = 24 + page_size;
    let mut commits = 0;
    let mut offset = 32;
    while offset + frame_size <= bytes.len() {
        if &bytes[offset + 8..offset + 16] != header_salt {
            break;
        }
        let db_size = u32::from_be_bytes(bytes[offset + 4..offset + 8].try_into().unwrap());
        if db_size != 0 {
            commits += 1;
        }
        offset += frame_size;
    }
    commits
}

#[test]
fn reconcile_locations_commits_once_for_all_changed_present_matters() {
    for m in [2usize, 20usize] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("reconcile_{m}.db"));
        let b = calendar();
        let s = SqliteStore::open(&path).unwrap();
        let mut run = session(&b, &s, "seed", false);
        for i in 0..m {
            let msg = fixture(&format!("rec-{m}-{i}"), None);
            assert!(intake(&mut run, &msg, Kind::UserAction));
        }
        drop(run);

        let mut run = session(&b, &s, "reconcile", false);
        let before = wal_commit_count(&path);
        run.reconcile_mail_locations(|_| Ok(Some("Archive".into())))
            .unwrap();
        let commits = wal_commit_count(&path) - before;
        drop(run);

        assert_eq!(
            commits, 1,
            "expected 1 SQLite commit for M={m} changed matters"
        );
        let records = s.matters().unwrap();
        assert_eq!(records.len(), m);
        for record in records {
            assert_eq!(record.cache.mails[0].folder.as_deref(), Some("Archive"));
        }
    }
}

#[test]
fn reconcile_locations_keeps_memory_and_store_consistent_on_mid_loop_error() {
    let b = calendar();
    let s = SqliteStore::in_memory().unwrap();
    let mut run = session(&b, &s, "seed", false);
    let m1 = fixture("err-m1", None);
    let m2 = fixture("err-m2", None);
    assert!(intake(&mut run, &m1, Kind::UserAction));
    assert!(intake(&mut run, &m2, Kind::UserAction));
    drop(run);

    // Order the two matters by UID (matching Session::records BTreeMap order):
    // matter 0 is present & changed (staged in changed_present), while matter 1 is
    // absent and triggers a calendar service error in self.journal(...).
    let mut matters = s.matters().unwrap();
    matters.sort_by(|a, b| a.matter.uid.cmp(&b.matter.uid));
    assert_eq!(matters.len(), 2);
    let first_key = matters[0].matter.mails[0].key.clone();

    let mut run = session(&b, &s, "reconcile-err", false);
    let before_plan_len = run.plan.len();
    *b.next_mutation.borrow_mut() =
        Some(Err(CalendarError::Service("calendar unavailable".into())));
    let err = run
        .reconcile_mail_locations(|k| {
            if *k == first_key {
                Ok(Some("Archive".into()))
            } else {
                Ok(None)
            }
        })
        .unwrap_err();
    assert!(
        err.contains("calendar unavailable"),
        "unexpected err: {err}"
    );
    // Neither in-memory plan nor records nor store should reflect the uncommitted first matter.
    assert_eq!(run.plan.len(), before_plan_len);
    // Re-running with the original folder ("Inbox") produces no refresh plan entry, proving
    // in-memory `self.records` was not mutated to "Archive" during the failed pass.
    run.reconcile_mail_locations(|_| Ok(Some("Inbox".into())))
        .unwrap();
    assert_eq!(run.plan.len(), before_plan_len);
    drop(run);
    for record in s.matters().unwrap() {
        for cached in &record.cache.mails {
            assert_ne!(cached.folder.as_deref(), Some("Archive"));
        }
    }
}
