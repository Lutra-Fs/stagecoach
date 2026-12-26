use super::*;
use stagecoach_journal::testing::FakeMail;
use stagecoach_store::SqliteStore;
use stagecoach_types::matter::{LinkedMail, MatterKind, QuestionKind, State};
use std::os::unix::fs::{symlink, PermissionsExt};

pub(super) fn credentials() -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "synthetic\nexample\n").unwrap();
    std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    file
}
#[test]
fn secrets_and_configuration() {
    let file = credentials();
    assert!(secret(file.path()).is_ok());
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("link");
    symlink(file.path(), &link).unwrap();
    assert!(secret(&link).is_err());
    std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(secret(file.path()).is_err());
    let c: Config = toml::from_str("").unwrap();
    assert!(!c.watch.enabled && !c.watch.archive_mail_on_todo_done);
}
pub(super) fn config() -> Config {
    toml::from_str(
        r#"
    [calendar]
    home="http://127.0.0.1:9/dav/"
    secret_file="unused"
    timezone="UTC"
    todo_list="Tasks"
    waiting_list="Waiting"
    [matters]
    enabled=true
    "#,
    )
    .unwrap()
}
pub(super) const ICS:&str="BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:test-task\r\nSUMMARY:Check\r\nSTATUS:COMPLETED\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
#[test]
fn phone_completion_clears_question_once_and_archives_only_safe_mail() {
    for enabled in [false, true] {
        let store = SqliteStore::in_memory().unwrap();
        let mut todo = stagecoach_calendula::todo::todo(ICS, "Tasks", "task", Some("UTC")).unwrap();
        todo.status = None;
        let mut row =
            stagecoach_matters::live::new_record(todo.clone(), MatterKind::UserAction, vec![]);
        row.question = Some(QuestionKind::TurnChange.question("q".into(), "Check?".into()));
        let messages = (1..=3)
            .map(|id| {
                imap::parse(
                    format!("Message-ID: <m{id}@example.test>\r\nSubject: Check\r\n\r\nBody")
                        .as_bytes(),
                    INBOX,
                    id,
                    false,
                    id == 2,
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        for m in &messages {
            row.matter.mails.push(LinkedMail {
                key: m.envelope.key.clone(),
                message_id: Some(m.envelope.key.0.clone()),
                ask: None,
                sender_domain: None,
                sent_at: None,
            });
        }
        store.set_hands_off(&messages[2].envelope.key, 1).unwrap();
        store
            .publish_matter_census(&[row], &["Tasks".into()].into())
            .unwrap();
        let mail = FakeMail::new(messages.clone());
        let core = Arc::new(Core::new(mail.clone(), store, vec![]).with_calendar(
            Box::new(stagecoach_calendula::testing::FakeCalendar::new(
                vec![],
                vec![],
            )),
            "UTC".into(),
        ));
        let mut cfg = config();
        cfg.watch.archive_mail_on_todo_done = enabled;
        let r = Reducer {
            core: core.clone(),
            cfg: Arc::new(cfg),
            judge: mpsc::channel(1).0,
            flush: mpsc::channel(1).0,
            reconcile: mpsc::channel(1).0,
        };
        todo.status = Some("COMPLETED".into());
        todo.revision = Some("\"2\"".into());
        for _ in 0..2 {
            r.reduce(DomainEvent::TodoCompletedOnPhone(
                Box::new(todo.clone()),
                None,
            ))
            .unwrap();
        }
        let mut stale = todo.clone();
        stale.revision = Some("\"stale\"".into());
        stale.status = None;
        assert!(r
            .reduce(DomainEvent::TodoEditedOnPhone(Box::new(stale), None))
            .is_err());
        let s = core.store();
        let row = s.matter(&todo.uid).unwrap().unwrap();
        assert_eq!(row.matter.state, State::Done);
        assert!(row.question.is_none());
        assert_eq!(s.matter_deliveries().unwrap().len(), 1);
        let moves = s.recent_moves(10).unwrap();
        assert_eq!(moves.len(), usize::from(enabled));
        for (i, m) in messages.iter().enumerate() {
            assert_eq!(
                mail.find(INBOX, &m.envelope.key).unwrap().is_some(),
                i != 0 || !enabled
            );
        }
        if enabled {
            stagecoach_journal::Mover::new(&mail, s, Vec::<String>::new())
                .undo(moves[0].id, "test")
                .unwrap();
            assert_eq!(mail.list(INBOX, 10).unwrap().len(), 3);
        }
    }
}

#[test]
fn orphan_cancellation_requires_absence_and_rechecks_when_the_folder_is_unavailable() {
    use stagecoach_calendula::testing::FakeCalendar;
    use stagecoach_types::calendar::Calendar;
    let store = SqliteStore::in_memory().unwrap();
    let calendars = ["Tasks", "Waiting"].map(|id| Calendar {
        id: id.into(),
        name: id.into(),
        components: None,
        timezone: None,
    });
    let cal = FakeCalendar::new(calendars.to_vec(), vec![]);
    let m = imap::parse(
        b"Message-ID: <orphan@example.test>\r\nSubject: Test\r\n\r\nBody",
        INBOX,
        1,
        false,
        false,
    )
    .unwrap();
    let key = m.envelope.key.clone();
    let mail = FakeMail::new([m.clone()]);
    let core =
        Arc::new(Core::new(mail.clone(), store, vec![]).with_calendar(Box::new(cal), "UTC".into()));
    let mut cfg = config();
    cfg.classifier = Some(
        toml::from_str("base_url='https://example.test'\nmodel='synthetic'\nkey_file='unused'")
            .unwrap(),
    );
    let r = Reducer {
        core: core.clone(),
        cfg: Arc::new(cfg),
        judge: mpsc::channel(1).0,
        flush: mpsc::channel(1).0,
        reconcile: mpsc::channel(1).0,
    };
    let v = Verdict {
        key: key.clone(),
        body: VerdictBody::Judged {
            kind: Kind::UserAction,
            folder: None,
            content_class: "general".into(),
            suggest_delete: false,
            next_step: "Check".into(),
            deadline: None,
            events: vec![],
            attachment_unread: false,
        },
        at: now(),
        model: "fixture".into(),
        policy: "fixture".into(),
        score: None,
    };
    r.reduce(DomainEvent::MailJudged(Box::new((
        m.clone(),
        v.clone(),
        None,
    ))))
    .unwrap();
    mail.move_mail(&m.envelope.at, ARCHIVE).unwrap();
    r.reduce(DomainEvent::MailMovedOrDeleted(key.clone()))
        .unwrap();
    assert_eq!(core.store().matters().unwrap()[0].matter.state, State::Open);
    mail.remove(&mail.find(ARCHIVE, &key).unwrap().unwrap());
    mail.fail_find_after(1);
    assert!(r
        .reduce(DomainEvent::MailMovedOrDeleted(key.clone()))
        .is_err());
    assert_eq!(core.store().matters().unwrap()[0].matter.state, State::Open);
    r.reduce(DomainEvent::MailMovedOrDeleted(key)).unwrap();
    r.reduce(DomainEvent::MailJudged(Box::new((m, v, None))))
        .unwrap();
    let row = core.store().matters().unwrap().remove(0);
    assert_eq!(row.matter.state, State::Cancelled);
    assert_eq!(row.cache.todo.unwrap().status.as_deref(), Some("CANCELLED"));
}
