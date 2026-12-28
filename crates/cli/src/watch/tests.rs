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
        let mut todo = stagecoach_caldav::todo::todo(ICS, "Tasks", "task", Some("UTC")).unwrap();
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
            Box::new(stagecoach_caldav::testing::FakeCalendar::new(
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

fn judgment(mut cfg: Config, kind: Kind) -> (Reducer, FakeMail, Message, Verdict) {
    use stagecoach_caldav::testing::FakeCalendar;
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
        b"Message-ID: <judged@example.test>\r\nSubject: Test\r\n\r\nBody",
        INBOX,
        1,
        true,
        false,
    )
    .unwrap();
    let key = m.envelope.key.clone();
    let mail = FakeMail::new([m.clone()]);
    let core = Arc::new(
        Core::new(mail.clone(), store, cfg.folders.clone())
            .with_calendar(Box::new(cal), "UTC".into()),
    );

    cfg.classifier = Some(
        toml::from_str("base_url='https://example.test'\nmodel='synthetic'\nkey_file='unused'")
            .unwrap(),
    );
    let r = Reducer {
        core,
        cfg: Arc::new(cfg),
        judge: mpsc::channel(1).0,
        flush: mpsc::channel(1).0,
        reconcile: mpsc::channel(1).0,
    };
    let v = Verdict {
        key,
        body: VerdictBody::Judged {
            kind,
            folder: None,
            content_class: "merchant_promotion".into(),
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
    (r, mail, m, v)
}

#[test]
fn orphan_cancellation_requires_absence_and_rechecks_when_the_folder_is_unavailable() {
    let (r, mail, m, v) = judgment(config(), Kind::UserAction);
    let core = &r.core;
    let key = v.key.clone();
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

fn apply_judgment(r: &Reducer, m: Message, v: &Verdict) {
    r.reduce(DomainEvent::MailJudged(Box::new((m, v.clone(), None))))
        .unwrap();
    let store = r.core.store();
    assert_eq!(store.verdict(&v.key).unwrap().as_ref(), Some(v));
    assert!(store.pending_matter_inputs().unwrap().next().is_none());
}

#[test]
fn watch_filing_has_a_reversible_receipt() {
    for destination in [ARCHIVE, "Orders", TRASH] {
        let mut cfg = config();
        cfg.folders = vec!["Orders".into()];
        cfg.auto_move.folders = cfg.folders.clone();
        cfg.auto_move.allow_trash = destination == TRASH;
        let (r, mail, m, mut v) = judgment(cfg, Kind::OptionalReading);
        if let VerdictBody::Judged {
            folder,
            suggest_delete,
            ..
        } = &mut v.body
        {
            *folder = (destination == "Orders").then(|| destination.into());
            *suggest_delete = folder.is_none();
        }
        apply_judgment(&r, m, &v);
        let store = r.core.store();
        let moves = store.recent_moves(10).unwrap();
        assert_eq!(moves.len(), 1);
        let receipt = &moves[0];
        assert_eq!(receipt.via, "watch");
        assert_eq!(receipt.state, MoveState::Executed);
        assert!(receipt.set_id.is_some() && receipt.label.is_some());
        assert!(mail.find(destination, &v.key).unwrap().is_some());
        assert!(mail.find(INBOX, &v.key).unwrap().is_none());
        Mover::new(&mail, store, r.cfg.folders.clone())
            .undo(receipt.id, "test")
            .unwrap();
        assert!(mail.find(INBOX, &v.key).unwrap().is_some());
        assert!(mail.find(destination, &v.key).unwrap().is_none());
    }
}

#[test]
fn watch_respects_protections_and_rechecks_live_flags() {
    for case in [
        "flagged",
        "hands_off",
        "action",
        "review",
        "attachment",
        "live_flag",
        "live_unseen",
        "service",
    ] {
        let mut cfg = config();
        cfg.calendar.as_mut().unwrap().event_calendar = Some("Events".into());
        let kind = if case == "action" {
            Kind::UserAction
        } else {
            Kind::Reference
        };
        let (r, mail, mut m, mut v) = judgment(cfg, kind);
        let store = r.core.store();
        let VerdictBody::Judged {
            events,
            attachment_unread,
            ..
        } = &mut v.body
        else {
            unreachable!()
        };
        match case {
            "flagged" => m.envelope.flagged = true,
            "hands_off" => store.set_hands_off(&v.key, 1).unwrap(),
            "action" => (),
            "review" => events.push(MailEventCandidate {
                title: "Tentative".into(),
                start: "2030-01-01".into(),
                end: None,
                location: None,
                confirmed: false,
                has_attendees: false,
                change_kind: EventChangeKind::Create,
            }),
            "attachment" => *attachment_unread = true,
            "live_flag" | "live_unseen" => {
                let mut live = m.clone();
                live.envelope.flagged = case == "live_flag";
                live.envelope.seen = case != "live_unseen";
                mail.insert(live);
            }
            "service" => mail.fail_find_after(1),
            _ => unreachable!(),
        }
        apply_judgment(&r, m, &v);
        assert_eq!(
            reviews::pending(store).unwrap().contains(&v.key),
            case == "review"
        );
        assert!(store.recent_moves(10).unwrap().is_empty(), "{case}");
        assert!(mail.find(INBOX, &v.key).unwrap().is_some(), "{case}");
    }
}

#[test]
fn watch_requires_a_low_score_for_both_configured_second_opinions() {
    for decider in [false, true] {
        for score in [None, Some(0.1), Some(0.9)] {
            let mut cfg = config();
            let settings = "base_url='https://example.test'\nmodel='fixture'\nkey_file='unused'\nbody_chars=100\ntimeout_seconds=1";
            if decider {
                cfg.decider = Some(toml::from_str(settings).unwrap());
            } else {
                cfg.scorer = Some(toml::from_str(settings).unwrap());
            }
            let (r, mail, m, mut v) = judgment(cfg, Kind::Reference);
            v.score = score;
            apply_judgment(&r, m, &v);
            assert_eq!(
                mail.find(ARCHIVE, &v.key).unwrap().is_some(),
                score == Some(0.1)
            );
            assert_eq!(
                mail.find(INBOX, &v.key).unwrap().is_some(),
                score != Some(0.1)
            );
        }
    }
}

#[test]
fn watch_auto_move_failure_keeps_the_judgment_and_the_mail_in_inbox() {
    use stagecoach_journal::testing::MoveFault;
    // A lost connection after the intent leaves a receipt to reconcile; a refusal is closed
    // as rejected at once. Neither may undo the judgment or the matter intake.
    for (fault, state, open) in [
        (MoveFault::ServiceBefore, MoveState::Intent, true),
        (MoveFault::Refuse, MoveState::Rejected, false),
    ] {
        let (r, mail, m, v) = judgment(config(), Kind::Reference);
        mail.script(fault);
        apply_judgment(&r, m, &v);
        let store = r.core.store();
        let moves = store.recent_moves(10).unwrap();
        assert_eq!(moves.len(), 1, "{fault:?}");
        assert_eq!(
            (moves[0].state, moves[0].via.as_str()),
            (state, "watch"),
            "{fault:?}"
        );
        assert!(mail.find(INBOX, &v.key).unwrap().is_some(), "{fault:?}");
        assert!(mail.find(ARCHIVE, &v.key).unwrap().is_none(), "{fault:?}");
        assert_eq!(
            store.open_intents().unwrap().len(),
            usize::from(open),
            "{fault:?}"
        );
        // Reconciliation closes the open intent without moving anything.
        let outcomes = Mover::new(&mail, store, Vec::<String>::new())
            .reconcile()
            .unwrap();
        assert_eq!(outcomes.len(), usize::from(open), "{fault:?}");
        assert!(store.open_intents().unwrap().is_empty(), "{fault:?}");
        assert!(mail.find(INBOX, &v.key).unwrap().is_some(), "{fault:?}");
    }
}
