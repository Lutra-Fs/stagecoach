use super::*;
use serde_json::json;
use stagecoach_caldav::testing::FakeCalendar;
use stagecoach_journal::testing::FakeMail;
use stagecoach_matters::live::{Session, DELETED};
use stagecoach_store::SqliteStore;
use stagecoach_types::{
    calendar::{Calendar, CalendarBackend},
    matter::Answer,
    Kind, Message, Verdict, VerdictBody,
};

fn calendar() -> FakeCalendar {
    FakeCalendar::new(
        ["action", "waiting", "personal"]
            .map(|list| Calendar {
                id: list.into(),
                name: list.into(),
                components: None,
                timezone: None,
            })
            .to_vec(),
        vec![],
    )
}
fn mail(n: u8, parent: Option<u8>, kind: Kind) -> (Message, Verdict) {
    let m:Message=serde_json::from_value(json!({"envelope":{"key":n.to_string(),"at":{"id":n.to_string(),"folder":"Inbox"},"from_name":"A","from_addr":"a@example.test","subject":"Ask","date":"2026-11-20","seen":true,"flagged":false,"has_attachment":false},"in_reply_to":parent.map(|n|n.to_string()).into_iter().collect::<Vec<_>>(),"body_text":"","attachments":[]})).unwrap();
    let v = Verdict {
        key: m.envelope.key.clone(),
        body: VerdictBody::Judged {
            kind,
            next_step: format!("Step {n}"),
            deadline: None,
            folder: None,
            content_class: "action".into(),
            suggest_delete: false,
            events: vec![],
            attachment_unread: false,
        },
        model: "fixture".into(),
        policy: "fixture".into(),
        score: None,
        at: 0,
    };
    (m, v)
}
fn sync(b: &dyn CalendarBackend, s: &dyn Store, set: &str) {
    let mut report = stagecoach_sync::run::Report {
        matter_set: Some(set.into()),
        ..Default::default()
    };
    stagecoach_sync::matters::apply(
        b,
        s,
        &FakeMail::default(),
        stagecoach_sync::matters::Config {
            event_calendar: None,
            lists: Some(stagecoach_matters::live::ListScope {
                action: "action",
                waiting: "waiting",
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
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}
fn undo(core: &Core, set: &str) -> Value {
    core.act(ActInput::Undo { set_id: set.into() }, &Ctx::new("owner"))
        .unwrap()
}
fn core(b: FakeCalendar, s: SqliteStore) -> Core {
    Core::new(FakeMail::default(), s, vec![])
        .with_calendar(Box::new(b), "UTC".into())
        .with_todo_lists(Some("action".into()), Some("waiting".into()), None)
}
/// A move whose outcome is unknown is reported and left; the matter changes of other
/// mail in the set are independent of it and are still corrected.
#[test]
fn mixed_set_reports_the_uncertain_move_and_still_corrects_an_earlier_matter() {
    for parent in [None, Some(1)] {
        let b = calendar();
        let s = SqliteStore::in_memory().unwrap();
        let set = "mixed";
        let (first, v) = mail(1, None, Kind::UserAction);
        s.publish_matter_mail(&first, &v).unwrap();
        sync(&b, &s, set);
        let pending = s
            .begin_move(
                stagecoach_types::MoveIntent {
                    key: &stagecoach_types::MailKey("unsettled".into()),
                    from: "Inbox",
                    to: "Archive",
                    via: "fixture",
                    at: 0,
                    set_id: Some(set),
                    label: None,
                },
                None,
            )
            .unwrap();
        s.finish_move(pending, stagecoach_types::MoveState::Unverified)
            .unwrap();
        let (second, v) = mail(2, parent, Kind::UserAction);
        s.publish_matter_mail(&second, &v).unwrap();
        sync(&b, &s, set);
        let core = core(b, s);
        let result = undo(&core, set);
        assert_eq!(result["incomplete"], true);
        let note = result["undo_note"].as_str().unwrap();
        assert!(note.contains("unsettled"), "{note}");
        assert!(note.contains("unverified"), "{note}");
        assert_eq!(note.matches("unsettled").count(), 1, "{note}");
        assert!(core.store.matters().unwrap().is_empty());
        let unverified = core
            .store()
            .recent_moves(10)
            .unwrap()
            .into_iter()
            .find(|m| m.key.0 == "unsettled")
            .unwrap();
        assert_eq!(unverified.state, stagecoach_types::MoveState::Unverified);
    }
}

#[test]
fn undo_corrects_interleaved_matter_histories_in_reverse_order() {
    let backend = calendar();
    let store = SqliteStore::in_memory().unwrap();
    for (key, parent) in [(1, None), (2, None), (3, Some(1))] {
        let (message, verdict) = mail(key, parent, Kind::UserAction);
        store.publish_matter_mail(&message, &verdict).unwrap();
        sync(&backend, &store, "one-set");
    }
    let core = core(backend, store);
    assert_eq!(undo(&core, "one-set")["incomplete"], false);
    assert!(core.store.matters().unwrap().is_empty());
}

#[test]
fn newer_uncertain_move_stops_undo_before_an_older_calendar_requires_configuration() {
    let backend = calendar();
    let store = SqliteStore::in_memory().unwrap();
    let set = "mixed-no-calendar";
    let (message, verdict) = mail(1, None, Kind::UserAction);
    store.publish_matter_mail(&message, &verdict).unwrap();
    sync(&backend, &store, set);
    let pending = store
        .begin_move(
            stagecoach_types::MoveIntent {
                key: &stagecoach_types::MailKey("newer".into()),
                from: "Inbox",
                to: "Archive",
                via: "fixture",
                at: 0,
                set_id: Some(set),
                label: None,
            },
            None,
        )
        .unwrap();
    store
        .finish_move(pending, stagecoach_types::MoveState::Unverified)
        .unwrap();
    let core = Core::new(FakeMail::default(), store, vec![]);
    let result = undo(&core, set);
    assert_eq!(result["incomplete"], true);
    assert!(result["undo_note"].as_str().unwrap().contains("newer"));
    assert_eq!(core.store.matters().unwrap().len(), 1);
}

#[test]
fn an_interrupted_older_receipt_preserves_the_reversal_of_a_complete_later_edit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = stagecoach_store::SqliteStore::open(&path).unwrap();
    let backend = calendar();
    let set = "interleaved-receipts";
    for (n, parent) in [(1, None), (2, Some(1))] {
        let (message, verdict) = mail(n, parent, Kind::UserAction);
        store.publish_matter_mail(&message, &verdict).unwrap();
        sync(&backend, &store, set);
    }
    // Reproduce a concurrent outbox insert between the first write and its metadata commit.
    let core = Core::new(FakeMail::default(), store, vec![])
        .with_calendar(Box::new(backend), "UTC".into())
        .with_todo_lists(Some("action".into()), Some("waiting".into()), None);
    let mut owner = Ctx::new("owner");
    owner.set_id = set.into();
    let pending = core
        .send(
            json!({"to":"a@example.test","subject":"fixture","body":"fixture"}),
            &owner,
        )
        .unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("UPDATE calendar_changes SET seq=seq*2", [])
        .unwrap();
    db.execute(
        "UPDATE outbox SET seq=(SELECT MIN(seq)+1 FROM calendar_changes) WHERE id=?1",
        [pending["pending_id"].as_str().unwrap()],
    )
    .unwrap();
    db.execute(
        "UPDATE change_seq SET next=(SELECT MAX(seq)+1 FROM calendar_changes)",
        [],
    )
    .unwrap();
    let result = undo(&core, set);
    assert_eq!(result["incomplete"], true);
    let note = result["undo_note"].as_str().unwrap();
    assert!(note.contains("intervened"), "{note}");
    // The interrupted matter's rows wait for review, each said once as skipped.
    assert!(note.contains("skipped to-do"), "{note}");
    assert!(note.matches("intervened").count() == 1, "{note}");
    let remaining = core.store.matters().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].matter.mails.len(), 1);
    assert_eq!(remaining[0].matter.mails[0].key.0, "1");
    // The prepared send inside that history is independent of it: the undo discards it,
    // so nothing in the reviewed set can still be confirmed.
    assert_eq!(
        core.store
            .outbox(pending["pending_id"].as_str().unwrap())
            .unwrap()
            .unwrap()
            .state,
        stagecoach_types::OutboxState::Discarded
    );
}

#[test]
fn public_transfer_correction_refuses_phone_move_or_edit_before_writing() {
    for moved in [false, true] {
        let b = calendar();
        let s = SqliteStore::in_memory().unwrap();
        for (set, (m, v)) in [
            ("before", mail(1, None, Kind::Waiting)),
            ("transfer", mail(2, Some(1), Kind::UserAction)),
        ] {
            s.publish_matter_mail(&m, &v).unwrap();
            sync(&b, &s, set);
        }
        let mut events = b.events.borrow_mut();
        let active = events.iter_mut().find(|e| e.calendar == "action").unwrap();
        if moved {
            active.calendar = "personal".into();
        } else {
            active.revision = Some("phone".into());
            active.title = "Phone edit".into();
        }
        let expected = events.clone();
        drop(events);
        let core = core(b, s);
        assert_eq!(undo(&core, "transfer")["incomplete"], true);
        let b = core.calendar.as_ref().unwrap().lock().unwrap();
        for list in ["waiting", "action", "personal"] {
            assert_eq!(
                b.todos(list).unwrap().todos,
                expected
                    .iter()
                    .filter(|e| e.calendar == list)
                    .cloned()
                    .collect::<Vec<_>>()
            );
        }
        assert_eq!(core.store.calendar_changes().unwrap().len(), 5);
    }
}
#[test]
fn public_restore_correction_keeps_deletion_question_until_owner_restores_again() {
    let b = calendar();
    let s = SqliteStore::in_memory().unwrap();
    let (first, v) = mail(1, None, Kind::UserAction);
    s.publish_matter_mail(&first, &v).unwrap();
    sync(&b, &s, "initial");
    let missing = b.events.borrow_mut().pop().unwrap().uid;
    drop(
        Session::open(
            &b,
            &s,
            stagecoach_matters::live::ListScope {
                action: "action",
                waiting: "waiting",
                groups: &Default::default(),
            },
            "detect",
            false,
        )
        .unwrap(),
    );
    let mut original = s.matters().unwrap().pop().unwrap();
    let question = original.question.as_mut().unwrap();
    assert_eq!(question.prompt.text, DELETED);
    question.prompt.text = "Restore this missing task?".into();
    s.save_matter(&original).unwrap();
    let mut run = Session::open(
        &b,
        &s,
        stagecoach_matters::live::ListScope {
            action: "action",
            waiting: "waiting",
            groups: &Default::default(),
        },
        "restore",
        false,
    )
    .unwrap();
    run.answer(
        &original.matter.uid,
        &original.question.unwrap().prompt.id,
        Answer::Restore,
    )
    .unwrap();
    drop(run);
    let restored = b.todos("action").unwrap().todos[0].uid.clone();
    let core = core(b, s);
    assert_eq!(undo(&core, "restore")["incomplete"], false);
    let b = core.calendar.as_ref().unwrap().lock().unwrap();
    let s = &*core.store;
    sync(&**b, s, "after-undo");
    let (reply, v) = mail(2, Some(1), Kind::UserAction);
    s.publish_matter_mail(&reply, &v).unwrap();
    sync(&**b, s, "reply");
    let r = s.matters().unwrap().pop().unwrap();
    assert_eq!(r.todo_uid(), missing);
    assert_eq!(
        r.question.as_ref().unwrap().prompt.text,
        "Restore this missing task?"
    );
    assert!(s.matter_deliveries().unwrap().is_empty());
    assert_eq!(s.matter_inputs().unwrap().len(), 1);
    let copies = b.todos("action").unwrap().todos;
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].uid, restored);
    assert_ne!(restored, missing);
    assert_eq!(copies[0].status.as_deref(), Some("CANCELLED"));
    Session::open(
        &**b,
        s,
        stagecoach_matters::live::ListScope {
            action: "action",
            waiting: "waiting",
            groups: &Default::default(),
        },
        "again",
        false,
    )
    .unwrap()
    .answer(
        &r.matter.uid,
        &r.question.unwrap().prompt.id,
        Answer::Restore,
    )
    .unwrap();
    sync(&**b, s, "retry");
    let copies = b.todos("action").unwrap().todos;
    assert_eq!(copies.len(), 2);
    assert_eq!(
        copies
            .iter()
            .filter(|e| e.status.as_deref() != Some("CANCELLED"))
            .count(),
        1
    );
    assert!(b.todos("waiting").unwrap().todos.is_empty());
    let r = s.matters().unwrap().pop().unwrap();
    assert_ne!(r.todo_uid(), restored);
    assert!(r.matter.mails.iter().any(|m| m.key == reply.envelope.key));
}

#[test]
fn public_adoption_transfer_undo_keeps_the_parent_for_the_next_reply() {
    let b = calendar();
    let s = SqliteStore::in_memory().unwrap();
    let parent = "stagecoach-mail-1";
    let event = serde_json::from_value(json!({"id":"","uid":parent,"recurring":false,"sequence":0,"component":"todo","calendar":"waiting","title":"Original","attendees":[],"busy":false})).unwrap();
    use stagecoach_journal::calendar::{execute_in_set, Write};
    execute_in_set(&b, &s, Write::Create(event), Some("card")).unwrap();
    let (m, v) = mail(2, Some(1), Kind::UserAction);
    s.publish_matter_mail(&m, &v).unwrap();
    sync(&b, &s, "adopt");
    assert_eq!(s.matters().unwrap()[0].calendar, "action");
    let core = core(b, s);
    assert_eq!(undo(&core, "adopt")["incomplete"], false);
    let b = core.calendar.as_ref().unwrap().lock().unwrap();
    let s = &*core.store;
    let active = || {
        b.calendars()
            .unwrap()
            .iter()
            .flat_map(|c| b.todos(&c.id).unwrap().todos)
            .filter(|e| !matches!(e.status.as_deref(), Some("CANCELLED" | "COMPLETED")))
            .map(|e| (e.calendar, e.uid))
            .collect::<Vec<_>>()
    };
    let returned = active();
    assert_eq!(returned.len(), 1);
    assert_eq!(returned[0].0, "waiting");
    assert_ne!(returned[0].1, parent);
    let (next, v) = mail(3, Some(1), Kind::UserAction);
    s.publish_matter_mail(&next, &v).unwrap();
    sync(&**b, s, "next");
    let copies = active();
    assert_eq!(copies.len(), 1);
    let record = s.matters().unwrap().pop().unwrap();
    assert_eq!(record.matter.uid, parent);
    assert_eq!(
        (&copies[0].0[..], &copies[0].1[..]),
        ("action", record.todo_uid())
    );
    assert_eq!(record.matter.mails.len(), 1);
    assert_eq!(record.matter.mails[0].key, next.envelope.key);
    assert!(!record.matter.keys.iter().any(|k| k.value == "2"));
}
