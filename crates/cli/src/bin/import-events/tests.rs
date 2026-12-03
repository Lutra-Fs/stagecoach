use super::import::{EventStore, Report};
use rusqlite::{params, Connection};
use serde_json::{json, to_value};
use stagecoach_calendula::testing::FakeCalendar;
use stagecoach_matters::live::ListGroups;
use stagecoach_store::SqliteStore;
use stagecoach_types::{calendar::*, matter::*, Store};

const REPLY_QUESTION: &str =
    "对方已经回复了你（可能是你用学生邮箱回的）：这一步做完了吗？做完了我就改成等对方回复。";
const NEWS_QUESTION: &str =
    "新邮件看起来是对方在处理了：你这一步已经做完了吗？做完了我就改成等回复。";

struct Fixture {
    dir: tempfile::TempDir,
    source: Connection,
    calendar: FakeCalendar,
    store: SqliteStore,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let source = Connection::open(dir.path().join("events")).unwrap();
        source
            .execute_batch(include_str!("fixtures/events.sql"))
            .unwrap();
        let lists = ["action", "school", "waiting", "outside"].map(|id| Calendar {
            id: id.into(),
            name: id.into(),
            components: None,
            timezone: None,
        });
        let calendar = FakeCalendar::new(lists.to_vec(), Vec::new());
        calendar.panic_after_write.set(true);
        Self {
            source,
            calendar,
            store: SqliteStore::open(dir.path().join("stagecoach")).unwrap(),
            dir,
        }
    }
    fn event(&self, id: &str, state: &str, uid: Option<&str>) {
        self.source.execute("INSERT INTO events(id,title,kind,state,created_at,updated_at,changed_at) VALUES(?,?,'deferred',?,'t','t','t')",
                            params![id,format!("legacy {id}"),state]).unwrap();
        if let Some(uid) = uid {
            self.source.execute("INSERT INTO event_reminders VALUES(?,?,'old list','old object','{}','linked','t','t')", params![id,uid]).unwrap();
        }
    }
    fn question(&self, id: &str, text: &str) {
        self.source
            .execute("UPDATE events SET question=? WHERE id=?", [text, id])
            .unwrap();
    }
    fn todo(&self, uid: &str, list: &str) {
        let event = serde_json::from_value(json!({
            "calendar":list,"id":format!("object-{uid}"),"uid":uid,"component":"todo",
            "sequence":0,"recurring":false,"title":"Phone title","attendees":[],"busy":false,
            "description":"Phone step","revision":"v3"
        }))
        .unwrap();
        self.calendar.events.borrow_mut().push(event);
    }
    fn run(&self, dry: bool) -> Report {
        EventStore::read(&self.dir.path().join("events"))
            .unwrap()
            .import(
                &self.calendar,
                &self.store,
                "action",
                "waiting",
                &ListGroups {
                    action_lists: Some(vec!["action".into(), "school".into()]),
                    waiting_lists: None,
                },
                dry,
            )
            .unwrap()
    }
}
#[test]
fn imports_open_and_snoozed_by_link_and_live_group_with_legacy_metadata() {
    let f = Fixture::new();
    f.event("a", "open", Some("phone-uid"));
    f.event("b", "snoozed", Some("event-b@example.test"));
    f.todo("phone-uid", "school");
    f.todo("event-b@example.test", "waiting");
    f.question("a", REPLY_QUESTION);
    f.source
        .execute_batch(
            "UPDATE events SET mem_ref='memory-7' WHERE id='a';
        INSERT INTO event_mails VALUES('a','old:1','<Case@Example>','Pay','reviewed',NULL,'t');
        INSERT INTO event_mails VALUES('a','old:2',NULL,NULL,'reviewed',NULL,'t');",
        )
        .unwrap();
    let keys = [
        "mid:Case@Example",
        "order:123",
        "ticket:PTN 12345",
        "quote:QTEN123456",
        "request:REQ2026-1234",
        "survey:someone:open",
    ];
    for key in keys.iter().chain(["reminder:phone-uid"].iter()) {
        f.source
            .execute("INSERT INTO event_keys VALUES('a',?)", [key])
            .unwrap();
    }
    let before = f.calendar.events.borrow().clone();
    assert!(f.run(false).notices.is_empty());
    let records = f.store.matters().unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].matter.kind, MatterKind::Waiting);
    let r = &records[1];
    assert_eq!(r.calendar, "school");
    assert_eq!(r.todo_uid(), "phone-uid");
    assert_eq!(r.matter.kind, MatterKind::UserAction);
    assert_eq!(r.matter.title, "Phone title");
    let mut expected = keys.to_vec();
    expected.sort();
    assert_eq!(
        r.matter
            .keys
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(r.matter.mails[0].key.0, "Case@Example");
    assert_eq!(
        r.matter.mails[0].message_id.as_deref(),
        Some("Case@Example")
    );
    assert_eq!(r.matter.mails[0].ask.as_deref(), Some("Pay"));
    assert_eq!(r.matter.mails[1].key.0, "old:2");
    assert_eq!(r.details().mails.len(), 2);
    assert_eq!(r.question.as_ref().unwrap().prompt.text, REPLY_QUESTION);
    assert_eq!(r.mem_pointer.as_deref(), Some("memory-7"));
    assert_eq!(before, *f.calendar.events.borrow());
}

#[test]
fn unmatched_events_report_id_title_and_reason_and_closed_events_are_skipped() {
    let f = Fixture::new();
    for (id, state, uid) in [
        ("missing", "open", Some("gone")),
        ("outside", "open", Some("other")),
        ("unlinked", "open", None),
        ("stale", "open", Some("stale")),
        ("duplicate", "open", Some("dup")),
        ("done", "done", Some("one")),
        ("dismissed", "dismissed", Some("two")),
    ] {
        f.event(id, state, uid);
    }
    f.source
        .execute(
            "UPDATE event_reminders SET state='missing' WHERE event_id='stale'",
            [],
        )
        .unwrap();
    for (uid, list) in [
        ("other", "outside"),
        ("event-unlinked@example.test", "action"),
        ("stale", "action"),
        ("dup", "waiting"),
        ("dup", "school"),
        ("one", "waiting"),
        ("two", "action"),
    ] {
        f.todo(uid, list);
    }
    let before = f.calendar.events.borrow().clone();
    let report = f.run(false);
    assert_eq!(report.notices.len(), 5);
    for (id, reason) in [
        ("missing", "missing to-do"),
        ("outside", "outside the configured"),
        ("unlinked", "no linked"),
        ("stale", "no linked"),
        ("duplicate", "multiple"),
    ] {
        let notice = report.notices.iter().find(|n| n.event_id == id).unwrap();
        assert_eq!(notice.title, format!("legacy {id}"));
        assert!(notice.reason.contains(reason));
    }
    assert!(f.store.matters().unwrap().is_empty());
    assert_eq!(before, *f.calendar.events.borrow());
}

#[test]
fn preview_and_apply_match_for_conflicts_and_a_repeat_preserves_newer_state() {
    let f = Fixture::new();
    f.event("first", "open", Some("first-uid"));
    f.todo("first-uid", "action");
    f.source
        .execute("INSERT INTO event_keys VALUES('first','order:owned')", [])
        .unwrap();
    f.run(false);
    for id in ["second", "third"] {
        f.event(id, "open", Some(id));
        f.todo(id, "waiting");
        for key in ["order:owned", "ticket:shared"] {
            f.source
                .execute("INSERT INTO event_keys VALUES(?,?)", params![id, key])
                .unwrap();
        }
        f.source
            .execute(
                "INSERT INTO event_mails VALUES(?,'old','mail@test','ask','reviewed',NULL,'t')",
                [id],
            )
            .unwrap();
    }
    let source = f.dir.path().join("events");
    let bytes = std::fs::read(&source).unwrap();
    let before = to_value(f.store.matters().unwrap()).unwrap();
    let preview = f.run(true);
    assert_eq!(to_value(f.store.matters().unwrap()).unwrap(), before);
    let applied = f.run(false);
    assert_eq!(to_value(&preview).unwrap(), to_value(&applied).unwrap());
    assert_eq!(applied.records.len(), 2);
    assert_eq!(applied.records[0].matter.keys.len(), 1);
    assert!(applied.records[1].matter.keys.is_empty());
    assert!(applied.records[1].matter.mails.is_empty());
    for conflict in [
        "order:owned already belongs to first-uid",
        "ticket:shared already belongs to second",
        "mail@test already linked to second",
    ] {
        assert!(applied.notices.iter().any(|n| n.reason.contains(conflict)));
    }
    let mut record = f.store.matters().unwrap().remove(1);
    record.mem_pointer = Some("later memory".into());
    f.store.save_matter(&record).unwrap();
    let before = to_value(f.store.matters().unwrap()).unwrap();
    assert!(f.run(false).records.is_empty());
    assert_eq!(to_value(f.store.matters().unwrap()).unwrap(), before);
    assert_eq!(std::fs::read(&source).unwrap(), bytes);
}

#[test]
fn old_schema_without_reminders_or_optional_columns_reports_unlinked() {
    let f = Fixture::new();
    f.event("old", "open", None);
    f.source.execute_batch("DROP TABLE event_reminders; ALTER TABLE events DROP COLUMN question; ALTER TABLE events DROP COLUMN mem_ref;").unwrap();
    let report = f.run(false);
    assert!(report.records.is_empty());
    assert_eq!(report.notices[0].event_id, "old");
}

#[test]
fn reads_committed_wal_rows_and_uses_phone_status_and_question_premise() {
    let f = Fixture::new();
    f.source
        .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    for (id, status) in [
        ("completed", "COMPLETED"),
        ("cancelled", "CANCELLED"),
        ("active", "NEEDS-ACTION"),
    ] {
        f.event(id, "open", Some(id));
        f.todo(id, "action");
        let mut items = f.calendar.events.borrow_mut();
        let todo = items.last_mut().unwrap();
        todo.status = Some(status.into());
        todo.source = Some(format!("source of {id}"));
        todo.due = Some(EventTime::Date("2026-11-28".into()));
    }
    f.source
        .execute("UPDATE events SET question=?", [REPLY_QUESTION])
        .unwrap();
    f.question("active", "这一步已经做完了吗？做完了我就改成等对方回复。");
    let report = f.run(false);
    assert_eq!(report.records.len(), 3);
    let records = f.store.matters().unwrap();
    for r in records {
        assert!(r.cache.owner_due && r.cache.owner_description);
        let expected_state = match r.matter.uid.as_str() {
            "completed" => State::Done,
            "cancelled" => State::Cancelled,
            _ => State::Open,
        };
        assert_eq!(r.matter.state, expected_state);
        assert_eq!(r.cache.source, Some(format!("source of {}", r.matter.uid)));
        if expected_state == State::Open {
            assert_eq!(
                r.question.as_ref().unwrap().prompt.answers,
                [Answer::Wait, Answer::KeepOpen]
            );
        } else {
            assert!(r.question.is_none());
            assert!(report
                .notices
                .iter()
                .any(|n| n.event_id == r.matter.uid && n.reason.contains(REPLY_QUESTION)));
        }
        let todo = f
            .calendar
            .events
            .borrow()
            .iter()
            .find(|e| e.uid == r.matter.uid)
            .unwrap()
            .clone();
        assert!(r.same_step(&todo, MatterKind::UserAction));
        let mut edited = todo;
        edited.revision = Some("phone edit".into());
        assert!(!r.same_step(&edited, MatterKind::UserAction));
    }
}

#[test]
fn reports_ticked_follow_up_mem_and_outdated_turn_questions_in_preview_and_apply() {
    let f = Fixture::new();
    let cases = [
        (
            "ticked",
            "action",
            "你在 Reminders 勾掉了这条跟进：已经催过（继续等），还是有结果了？",
        ),
        (
            "mem",
            "action",
            "Mem 里这件事有几条并行的新记录，我接在了原来那条后面；要合并吗？",
        ),
        ("moved", "waiting", NEWS_QUESTION),
    ];
    for (id, list, question) in cases {
        f.event(id, "open", Some(id));
        f.todo(id, list);
        f.question(id, question);
    }
    for dry in [true, false] {
        let report = f.run(dry);
        assert_eq!(report.records.len(), cases.len());
        for (id, list, question) in cases {
            let record = report.records.iter().find(|r| r.todo_uid() == id).unwrap();
            assert!(record.question.is_none(), "{id}");
            assert_eq!(record.calendar, list);
            assert_eq!(record.matter.state, State::Open);
            assert!(report.notices.iter().any(|n| n.event_id == id
                && n.title == format!("legacy {id}")
                && n.reason.contains(question)));
        }
    }
    assert!(f
        .store
        .matters()
        .unwrap()
        .iter()
        .all(|r| r.question.is_none()));
}

#[test]
fn incomplete_census_reports_unresolved_and_an_unavailable_group_aborts_the_import() {
    let mut f = Fixture::new();
    f.event("one", "open", Some("one"));
    f.event("unknown", "open", Some("unreadable"));
    f.todo("one", "action");
    f.calendar.unreadable_todos.push("bad object".into());
    let preview = f.run(true);
    assert_eq!(preview.records.len(), 1);
    assert_eq!(preview.notices[0].event_id, "unknown");
    assert!(preview.notices[0].reason.contains("unresolved"));
    f.calendar.unavailable_todo_list = Some("waiting".into());
    let imported = EventStore::read(&f.dir.path().join("events"))
        .unwrap()
        .import(
            &f.calendar,
            &f.store,
            "action",
            "waiting",
            &ListGroups::default(),
            false,
        );
    assert!(imported.is_err());
    assert!(f.store.matters().unwrap().is_empty());
}

#[test]
fn merges_missing_metadata_into_the_bound_matter_and_keeps_owner_edits_on_retry() {
    let f = Fixture::new();
    f.event("legacy", "open", Some("phone"));
    f.todo("phone", "action");
    f.question("legacy", NEWS_QUESTION);
    f.source
        .execute_batch(
            "UPDATE events SET mem_ref='legacy memory';
        INSERT INTO event_keys VALUES('legacy','ticket:old');
        INSERT INTO event_mails VALUES('legacy','item','msg@example','step','legacy',NULL,'t');",
        )
        .unwrap();
    let mut existing = f
        .run(true)
        .records
        .remove(0)
        .map_question(|prompt| StoredQuestion {
            kind: QuestionKind::TurnChange,
            prompt,
        });
    existing.matter.uid = "stable".into();
    existing.cache.version = "earlier change".into();
    existing.matter.keys.clear();
    existing.matter.mails.clear();
    existing.cache.mails.clear();
    existing.question = None;
    existing.mem_pointer = Some("owner memory".into());
    f.store.save_matter(&existing).unwrap();
    let imported = f.run(false);
    assert!(imported
        .notices
        .iter()
        .any(|n| n.reason.contains("kept the existing Mem")));
    let mut rows = f.store.matters().unwrap();
    assert_eq!(rows.len(), 1);
    let mut merged = rows.remove(0);
    assert_eq!(merged.matter.uid, "stable");
    assert_ne!(merged.cache.version, existing.cache.version);
    assert_eq!(merged.matter.keys.len(), 1);
    assert_eq!(merged.matter.mails[0].ask.as_deref(), Some("step"));
    assert_eq!(merged.mem_pointer, existing.mem_pointer);
    assert_eq!(merged.question.as_ref().unwrap().prompt.text, NEWS_QUESTION);
    merged.question = None;
    f.store.save_matter(&merged).unwrap();
    assert!(f.run(false).records.is_empty());
    assert!(f.store.matters().unwrap()[0].question.is_none());
}

#[test]
fn preserves_existing_question_and_defers_changed_or_previously_rebound_todos() {
    let f = Fixture::new();
    for id in ["present", "changed", "rebound"] {
        f.event(id, "open", Some(id));
        f.todo(id, "action");
    }
    f.source
        .execute("UPDATE events SET question=?", [NEWS_QUESTION])
        .unwrap();
    for row in f.run(true).records {
        let mut r = row.map_question(|prompt| StoredQuestion {
            kind: QuestionKind::TurnChange,
            prompt,
        });
        match r.matter.uid.as_str() {
            "present" => r.question.as_mut().unwrap().prompt.text = "Current question".into(),
            "changed" => r.cache.todo.as_mut().unwrap().revision = Some("older".into()),
            _ => r.cache.todo.as_mut().unwrap().uid = "replacement".into(),
        }
        f.store.save_matter(&r).unwrap();
    }
    let result = f.run(false);
    assert_eq!(result.records.len(), 1);
    assert_eq!(
        result.records[0].question.as_ref().unwrap().text,
        "Current question"
    );
    assert!(result
        .notices
        .iter()
        .any(|n| n.event_id == "present" && n.reason.contains(NEWS_QUESTION)));
    for (id, reason) in [
        ("present", "kept the existing question"),
        ("changed", "sync the existing matter"),
        ("rebound", "different to-do"),
    ] {
        assert!(result
            .notices
            .iter()
            .any(|n| n.event_id == id && n.reason.contains(reason)));
    }
}

#[test]
fn failed_matter_save_rolls_back_its_receipt_and_retry_finishes() {
    let f = Fixture::new();
    f.event("one", "open", Some("phone"));
    f.todo("phone", "action");
    f.source
        .execute("INSERT INTO event_keys VALUES('one','mid:example')", [])
        .unwrap();
    let db = Connection::open(f.dir.path().join("stagecoach")).unwrap();
    db.execute_batch("CREATE TRIGGER refuse BEFORE INSERT ON matter_keys BEGIN SELECT RAISE(ABORT,'fixture failure'); END").unwrap();
    let error = EventStore::read(&f.dir.path().join("events"))
        .unwrap()
        .import(
            &f.calendar,
            &f.store,
            "action",
            "waiting",
            &ListGroups::default(),
            false,
        )
        .err()
        .unwrap();
    assert!(error.contains("save event one (phone)") && error.contains("fixture failure"));
    assert!(!f.store.imported_event("one").unwrap());
    assert!(f.store.matters().unwrap().is_empty());
    db.execute("DROP TRIGGER refuse", []).unwrap();
    assert_eq!(f.run(false).records.len(), 1);
    assert!(f.store.imported_event("one").unwrap());
}

#[test]
fn v2_import_receipt_survives_restart_and_prevents_reimport() {
    let mut f = Fixture::new();
    let target = f.dir.path().join("stagecoach");
    f.store = SqliteStore::open(&target).unwrap();
    f.event("event.1", "open", Some("one"));
    f.todo("one", "action");
    f.run(false);
    let first = f.store.matters().unwrap();
    assert_eq!(first.len(), 1);
    f.store = SqliteStore::open(&target).unwrap();
    assert!(f.store.imported_event("event.1").unwrap());
    f.question("event.1", "late import must not change this matter");
    f.run(false);
    assert_eq!(
        serde_json::to_value(f.store.matters().unwrap()).unwrap(),
        serde_json::to_value(first).unwrap()
    );
}

#[test]
fn imported_questions_are_visible_before_sync_for_missing_empty_or_partial_scope() {
    for scope in [None, Some("[]"), Some(r#"["action"]"#)] {
        let f = Fixture::new();
        if let Some(scope) = scope {
            f.store.put_setting("matters.list_scope", scope).unwrap();
        }
        f.event("a", "open", Some("a"));
        f.event("w", "open", Some("w"));
        f.todo("a", "school");
        f.todo("w", "waiting");
        f.question("a", REPLY_QUESTION);
        let before = f.store.matter_census().unwrap().calendars;
        f.run(true);
        assert_eq!(f.store.matter_census().unwrap().calendars, before);
        assert!(f.store.matters().unwrap().is_empty());
        let report = f.run(false);
        let view = stagecoach_matters::briefing(&f.store).unwrap();
        assert!(view.get("frozen").is_none());
        for (bucket, uid) in [("user_action", "a"), ("waiting", "w")] {
            assert_eq!(view[bucket].as_array().unwrap().len(), 1);
            let expected = report.records.iter().find(|r| r.matter.uid == uid).unwrap();
            if uid == "a" {
                assert_eq!(
                    view[bucket][0]["question"]["id"],
                    expected.question.as_ref().unwrap().id
                );
            } else {
                assert!(view[bucket][0]["question"].is_null());
            }
        }
        assert_eq!(
            f.store.matter_census().unwrap().calendars,
            ["action", "school", "waiting"].map(str::to_owned).into()
        );
    }
}

#[test]
fn failed_scope_publication_rolls_back_import_and_receipt() {
    let f = Fixture::new();
    f.event("a", "open", Some("a"));
    f.todo("a", "action");
    let db = Connection::open(f.dir.path().join("stagecoach")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_scope BEFORE INSERT ON settings
        WHEN NEW.key='matters.list_scope' BEGIN SELECT RAISE(ABORT, 'scope unavailable'); END;",
    )
    .unwrap();
    let result = EventStore::read(&f.dir.path().join("events"))
        .unwrap()
        .import(
            &f.calendar,
            &f.store,
            "action",
            "waiting",
            &ListGroups::default(),
            false,
        );
    assert!(result.err().unwrap().contains("scope unavailable"));
    assert!(f.store.matters().unwrap().is_empty());
    assert!(!f.store.imported_event("a").unwrap());
    assert!(f.store.matter_census().unwrap().calendars.is_empty());
    db.execute_batch("DROP TRIGGER fail_scope").unwrap();
    assert_eq!(f.run(false).records.len(), 1);
}
