use super::*;
use serde_json::json;
use stagecoach_calendula::testing::FakeCalendar;
use stagecoach_journal::testing::FakeMail;
use stagecoach_store::SqliteStore;
use stagecoach_types::{
    calendar::{
        BusyInterval, Calendar, CalendarBackend, CalendarError, CalendarMutation, CalendarObject,
        Census, Component, Event, EventTime,
    },
    BackendError, Envelope, Location, MailBackend, MailComposition, MailKey, Message, SavedDraft,
};
use std::{
    sync::{mpsc, Arc, Condvar, Mutex},
    time::Duration,
};

#[derive(Default)]
struct Gate {
    arrived: Mutex<bool>,
    arrived_cv: Condvar,
    open: Mutex<bool>,
    open_cv: Condvar,
}

impl Gate {
    fn arrive_and_wait(&self) {
        *self.arrived.lock().unwrap() = true;
        self.arrived_cv.notify_all();
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.open_cv.wait(open).unwrap();
        }
    }
    fn wait_arrived(&self) {
        let mut arrived = self.arrived.lock().unwrap();
        while !*arrived {
            arrived = self.arrived_cv.wait(arrived).unwrap();
        }
    }
    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.open_cv.notify_all();
    }
}

struct BlockingMail {
    inner: FakeMail,
    block_search: Arc<Gate>,
}

impl MailBackend for BlockingMail {
    fn search(
        &self,
        folder: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Envelope>, BackendError> {
        self.block_search.arrive_and_wait();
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
    fn list(&self, folder: &str, limit: usize) -> Result<Vec<Envelope>, BackendError> {
        self.inner.list(folder, limit)
    }
    fn read(&self, at: &Location) -> Result<Message, BackendError> {
        self.inner.read(at)
    }
    fn find(&self, folder: &str, key: &MailKey) -> Result<Option<Location>, BackendError> {
        self.inner.find(folder, key)
    }
    fn find_envelope(&self, folder: &str, key: &MailKey) -> Result<Option<Envelope>, BackendError> {
        self.inner.find_envelope(folder, key)
    }
    fn move_mail(&self, at: &Location, to_folder: &str) -> Result<(), BackendError> {
        self.inner.move_mail(at, to_folder)
    }
    fn folders(&self) -> Result<Vec<String>, BackendError> {
        self.inner.folders()
    }
}

struct BlockingCalendar {
    inner: FakeCalendar,
    block_create: Arc<Gate>,
}

impl CalendarBackend for BlockingCalendar {
    fn calendars(&self) -> Result<Vec<Calendar>, CalendarError> {
        self.inner.calendars()
    }
    fn has_event_uid(&self, calendar: &str, uid: &str) -> Result<bool, CalendarError> {
        self.inner.has_event_uid(calendar, uid)
    }
    fn events(&self, calendar: &str, from: &str, to: &str) -> Result<Vec<Event>, CalendarError> {
        self.inner.events(calendar, from, to)
    }
    fn todos(&self, calendar: &str) -> Result<Census, CalendarError> {
        self.inner.todos(calendar)
    }
    fn get(&self, calendar: &str, id: &str) -> Result<Event, CalendarError> {
        self.inner.get(calendar, id)
    }
    fn get_object(&self, calendar: &str, id: &str) -> Result<CalendarObject, CalendarError> {
        self.inner.get_object(calendar, id)
    }
    fn create(&self, event: &Event, confirmed: bool) -> Result<CalendarMutation, CalendarError> {
        self.block_create.arrive_and_wait();
        self.inner.create(event, confirmed)
    }
    fn update(
        &self,
        event: &Event,
        revision: &str,
        confirmed: bool,
    ) -> Result<CalendarMutation, CalendarError> {
        self.inner.update(event, revision, confirmed)
    }
    fn delete(
        &self,
        calendar: &str,
        id: &str,
        revision: &str,
        confirmed: bool,
    ) -> Result<CalendarMutation, CalendarError> {
        self.inner.delete(calendar, id, revision, confirmed)
    }
    fn free_busy(&self, from: &str, to: &str) -> Result<Vec<BusyInterval>, CalendarError> {
        self.inner.free_busy(from, to)
    }
}

fn fixture_message(key: &str, subject: &str) -> Message {
    serde_json::from_value(json!({
        "envelope": {
            "key": key,
            "at": { "id": key, "folder": "Inbox" },
            "from_name": "Sender",
            "from_addr": "sender@example.test",
            "subject": subject,
            "date": "2026-11-20T10:00:00Z",
            "seen": true,
            "flagged": false,
            "has_attachment": false
        },
        "body_text": "hello world",
        "attachments": []
    }))
    .unwrap()
}

fn fixture_calendars() -> Vec<Calendar> {
    ["personal", "action", "waiting"]
        .into_iter()
        .map(|id| Calendar {
            id: id.into(),
            name: id.into(),
            components: None,
            timezone: Some("UTC".into()),
        })
        .collect()
}

fn fixture_event(uid: &str, title: &str) -> Event {
    Event {
        uid: uid.into(),
        id: String::new(),
        calendar: "personal".into(),
        component: Component::Event,
        title: title.into(),
        start: Some(EventTime::DateTime("2026-11-25T10:00:00Z".into())),
        end: Some(EventTime::DateTime("2026-11-25T11:00:00Z".into())),
        timezone: Some("UTC".into()),
        location: None,
        description: None,
        busy: true,
        attendees: vec![],
        organizer: None,
        recurring: false,
        recurrence: None,
        recurrence_id: None,
        sequence: 0,
        status: None,
        transparency: None,
        due: None,
        completed: None,
        priority: None,
        revision: None,
        source: None,
    }
}

#[test]
fn sqlite_and_calendar_calls_complete_while_mail_backend_is_blocked() {
    let gate = Arc::new(Gate::default());
    let mail = BlockingMail {
        inner: FakeMail::new([fixture_message("m1", "Slow search target")]),
        block_search: gate.clone(),
    };
    let store = SqliteStore::in_memory().unwrap();
    let calendar = FakeCalendar::new(fixture_calendars(), vec![]);
    let core = Arc::new(
        Core::new(mail, store, vec!["Archive".into()])
            .with_calendar(Box::new(calendar), "UTC".into()),
    );

    let ctx = Ctx::new("owner");
    let pending = core
        .send_receipt(
            json!({ "to": "alice@example.test", "subject": "Hi", "body": "Body" }),
            &ctx,
        )
        .unwrap();

    // Prepare a calendar confirmation (with an attendee) so we can also confirm it while mail is blocked.
    let mut invited = fixture_event("uid-invited", "Team Sync");
    invited
        .attendees
        .push(stagecoach_types::calendar::Attendee {
            address: "bob@example.test".into(),
            status: None,
        });
    let cal_pending = match core
        .calendar_write(stagecoach_journal::calendar::Write::Create(invited), &ctx)
        .unwrap()
    {
        crate::calendar::CalendarWriteOutput::Pending(p) => p,
        crate::calendar::CalendarWriteOutput::Applied(_) => panic!("expected pending confirmation"),
    };
    let (_, cal_token) = core
        .confirmation_preview("owner", &cal_pending.pending_id)
        .unwrap();

    // Block Core::mail inside search().
    let core_search = core.clone();
    let search_thread = std::thread::spawn(move || {
        core_search
            .search(SearchInput {
                folder: "Inbox".into(),
                query: "Slow".into(),
                limit: 10,
                cursor: None,
            })
            .unwrap()
    });
    gate.wait_arrived();

    // All SQLite-only and calendar-only calls must complete without waiting for Core::mail.
    let (tx, rx) = mpsc::channel();
    let core_worker = core.clone();
    let ctx_worker = ctx.clone();
    let pending_id = pending.pending_id.clone();
    let cal_pending_id = cal_pending.pending_id.clone();
    let worker = std::thread::spawn(move || {
        let (preview, _token) = core_worker
            .confirmation_preview("owner", &pending_id)
            .unwrap();
        assert_eq!(preview["pending_id"], pending_id);

        let pending_refs = core_worker
            .pending_in_set(&ctx_worker.set_id, "owner")
            .unwrap();
        assert!(pending_refs.iter().any(|r| r.pending_id == pending_id));

        let recent = core_worker
            .changes_receipt(
                ChangesInput {
                    set_id: None,
                    pending_id: None,
                },
                &ctx_worker,
            )
            .unwrap();
        assert!(matches!(recent, ChangesOutput::Recent(_)));

        let by_pending = core_worker
            .changes_receipt(
                ChangesInput {
                    set_id: Some(ctx_worker.set_id.clone()),
                    pending_id: Some(pending_id.clone()),
                },
                &ctx_worker,
            )
            .unwrap();
        assert!(matches!(by_pending, ChangesOutput::Set(_)));

        let cal = core_worker
            .calendar_read(crate::calendar::ReadRequest::Calendars)
            .unwrap();
        assert!(matches!(cal, crate::registry::CallResult::Calendars(_)));

        let written = core_worker
            .calendar_write(
                stagecoach_journal::calendar::Write::Create(fixture_event("uid-direct", "Direct")),
                &ctx_worker,
            )
            .unwrap();
        assert!(matches!(
            written,
            crate::calendar::CalendarWriteOutput::Applied(_)
        ));

        let confirmed = core_worker
            .apply_receipt(
                json!({
                    "pending_id": cal_pending_id,
                    "action": "confirm",
                    "card_token": cal_token,
                }),
                &ctx_worker,
            )
            .unwrap();
        assert_eq!(confirmed.state, ItemState::Confirmed);

        tx.send(()).unwrap();
    });

    let finished = rx.recv_timeout(Duration::from_secs(5));
    gate.release();
    let search_out = search_thread.join().unwrap();
    assert_eq!(search_out.envelopes.len(), 1);
    worker.join().unwrap();
    assert!(
        finished.is_ok(),
        "SQLite and calendar calls stalled while Core::mail was blocked"
    );
}

#[test]
fn mail_and_sqlite_calls_complete_while_calendar_write_is_blocked() {
    let gate = Arc::new(Gate::default());
    let mail = FakeMail::new([fixture_message("m1", "Inbox Note")]);
    let store = SqliteStore::in_memory().unwrap();
    let calendar = BlockingCalendar {
        inner: FakeCalendar::new(fixture_calendars(), vec![]),
        block_create: gate.clone(),
    };
    let core = Arc::new(
        Core::new(mail, store, vec!["Archive".into()])
            .with_calendar(Box::new(calendar), "UTC".into()),
    );

    let ctx = Ctx::new("owner");
    let pending = core
        .send_receipt(
            json!({ "to": "alice@example.test", "subject": "Hi", "body": "Body" }),
            &ctx,
        )
        .unwrap();

    // Block Core::calendar (and OpLockGuard) inside calendar_write().
    let core_cal = core.clone();
    let ctx_cal = ctx.clone();
    let cal_thread = std::thread::spawn(move || {
        core_cal
            .calendar_write(
                stagecoach_journal::calendar::Write::Create(fixture_event("uid-slow", "Slow")),
                &ctx_cal,
            )
            .unwrap()
    });
    gate.wait_arrived();

    // Mail reads and SQLite-only confirmation_preview must complete while calendar_write is blocked.
    let (tx, rx) = mpsc::channel();
    let core_worker = core.clone();
    let pending_id = pending.pending_id.clone();
    let worker = std::thread::spawn(move || {
        let found = core_worker
            .search(SearchInput {
                folder: "Inbox".into(),
                query: "Inbox".into(),
                limit: 10,
                cursor: None,
            })
            .unwrap();
        assert_eq!(found.envelopes.len(), 1);

        let msg = core_worker
            .read(ReadInput {
                key: "m1".into(),
                folder: "Inbox".into(),
                part: None,
            })
            .unwrap();
        assert_eq!(msg.untrusted_mail.headers.subject, "Inbox Note");

        let (preview, _) = core_worker
            .confirmation_preview("owner", &pending_id)
            .unwrap();
        assert_eq!(preview["pending_id"], pending_id);

        tx.send(()).unwrap();
    });

    let finished = rx.recv_timeout(Duration::from_secs(5));
    gate.release();
    let write_out = cal_thread.join().unwrap();
    assert!(matches!(
        write_out,
        crate::calendar::CalendarWriteOutput::Applied(_)
    ));
    worker.join().unwrap();
    assert!(
        finished.is_ok(),
        "mail and confirmation_preview calls stalled while calendar_write was blocked"
    );
}

#[test]
fn concurrent_complete_matter_uid_act_receipt_and_calendar_write_do_not_deadlock() {
    let mail = FakeMail::new([
        fixture_message("k1", "Alpha"),
        fixture_message("k2", "Beta"),
        fixture_message("k3", "Gamma"),
    ]);
    let store = SqliteStore::in_memory().unwrap();
    let calendar = FakeCalendar::new(fixture_calendars(), vec![]);
    let core = Arc::new(
        Core::new(mail, store, vec!["Archive".into()])
            .with_calendar(Box::new(calendar), "UTC".into())
            .with_event_calendar(Some("personal".into()))
            .with_todo_lists(Some("action".into()), Some("waiting".into()), None),
    );

    let (done_tx, done_rx) = mpsc::channel();
    let iterations = 25;

    let c1 = core.clone();
    let tx1 = done_tx.clone();
    let t1 = std::thread::spawn(move || {
        for i in 0..iterations {
            let ctx = Ctx::new("owner");
            let _ = c1.complete_matter_uid(&format!("uid-{i}"), &ctx);
        }
        tx1.send("complete_matter_uid").unwrap();
    });

    let c2 = core.clone();
    let tx2 = done_tx.clone();
    let t2 = std::thread::spawn(move || {
        for _ in 0..iterations {
            let ctx = Ctx::new("owner");
            let _ = c2.act_receipt(
                ActInput::Archive {
                    keys: vec!["k1".into()],
                    folder: "Inbox".into(),
                },
                &ctx,
            );
            let undo_ctx = Ctx::new("owner");
            let _ = c2.act_receipt(
                ActInput::Undo {
                    set_id: ctx.set_id.clone(),
                },
                &undo_ctx,
            );
        }
        tx2.send("act_archive_undo").unwrap();
    });

    let c3 = core.clone();
    let tx3 = done_tx.clone();
    let t3 = std::thread::spawn(move || {
        for i in 0..iterations {
            let ctx = Ctx::new("owner");
            let _ = c3.act_receipt(
                ActInput::Todo {
                    key: "k2".into(),
                    folder: "Inbox".into(),
                    due: None,
                },
                &ctx,
            );
            let _ = c3.act_receipt(
                ActInput::Event(crate::calendar::MailEvent {
                    key: "k3".into(),
                    folder: "Inbox".into(),
                    title: Some(format!("Ev {i}")),
                    start: "2026-11-25T10:00:00Z".into(),
                    end: Some("2026-11-25T11:00:00Z".into()),
                    location: None,
                    description: None,
                }),
                &ctx,
            );
        }
        tx3.send("act_mail_calendar").unwrap();
    });

    let c4 = core.clone();
    let tx4 = done_tx;
    let t4 = std::thread::spawn(move || {
        for i in 0..iterations {
            let ctx = Ctx::new("owner");
            let _ = c4.calendar_write(
                stagecoach_journal::calendar::Write::Create(fixture_event(
                    &format!("stress-{i}"),
                    &format!("Stress {i}"),
                )),
                &ctx,
            );
            let _ = c4.calendar_read(crate::calendar::ReadRequest::Calendars);
        }
        tx4.send("calendar_write").unwrap();
    });

    for _ in 0..4 {
        done_rx
            .recv_timeout(Duration::from_secs(15))
            .expect("concurrent stress test deadlocked");
    }
    t1.join().unwrap();
    t2.join().unwrap();
    t3.join().unwrap();
    t4.join().unwrap();
}
