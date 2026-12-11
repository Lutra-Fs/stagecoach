use stagecoach_journal::testing::FakeMail;
use stagecoach_mcp::core::Core;
use stagecoach_store::SqliteStore;
use stagecoach_types::calendar::{Calendar, Component, Event, EventTime};

pub(crate) fn lists() -> stagecoach_mcp::calendar::Lists {
    stagecoach_mcp::calendar::Lists {
        groups: Default::default(),
        event_calendar: None,
        todo: Some("Admin".into()),
        waiting: Some("Waiting".into()),
        mail_link: Some("https://mail.example/{folder}/{key}".into()),
    }
}
pub(crate) fn two_calendars() -> stagecoach_calendula::testing::FakeCalendar {
    stagecoach_calendula::testing::FakeCalendar::new(
        vec![
            Calendar {
                id: "personal".into(),
                name: "Personal".into(),
                timezone: Some("UTC".into()),
                components: None,
            },
            Calendar {
                id: "cal-admin".into(),
                name: "Admin".into(),
                timezone: Some("UTC".into()),
                components: None,
            },
            Calendar {
                id: "cal-waiting".into(),
                name: "Waiting".into(),
                timezone: Some("UTC".into()),
                components: None,
            },
        ],
        vec![],
    )
}
pub(crate) fn core_with_lists(mail: FakeMail, store: SqliteStore) -> Core {
    Core::new(mail, store, vec![])
        .with_calendar(Box::new(two_calendars()), "UTC".into())
        .with_todo_lists(lists().todo, lists().waiting, lists().mail_link)
}
pub(crate) fn todo(uid: &str, due: Option<&str>, status: Option<&str>) -> Event {
    Event {
        id: format!("{uid}.ics"),
        uid: uid.into(),
        recurrence_id: None,
        recurring: false,
        component: Component::Todo,
        timezone: None,
        organizer: None,
        sequence: 0,
        status: status.map(str::to_owned),
        transparency: None,
        calendar: "personal".into(),
        title: format!("To-do {uid}"),
        start: None,
        end: None,
        due: due.map(|d| EventTime::Date(d.into())),
        completed: None,
        priority: Some(3),
        location: None,
        description: None,
        attendees: vec![],
        recurrence: None,
        revision: Some("\"r1\"".into()),
        source: None,
        busy: false,
    }
}
