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
            mail_only: None,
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

fn judgment(cfg: Config, kind: Kind) -> (Reducer, FakeMail, Message, Verdict) {
    let m = message("judged", &[]);
    judged(cfg, kind, m, lists(vec![]))
}
/// A mail in Inbox from `example.test`, answering the given parents.
fn message(id: &str, parents: &[&str]) -> Message {
    let references = parents
        .iter()
        .map(|parent| format!("References: <{parent}@example.test>\r\n"))
        .collect::<String>();
    imap::parse(
        format!("Message-ID: <{id}@example.test>\r\n{references}Subject: Test\r\n\r\nBody")
            .as_bytes(),
        INBOX,
        1,
        true,
        false,
    )
    .unwrap()
}
/// One plain open to-do of the Tasks list.
fn todo(uid: &str) -> Event {
    stagecoach_caldav::todo::todo(
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:{uid}\r\nSUMMARY:Pay\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
        )
        .as_str(),
        "Tasks",
        &format!("{uid}.ics"),
        Some("UTC"),
    )
    .unwrap()
}
/// The two configured lists as a fixture calendar holding these items.
fn lists(events: Vec<Event>) -> stagecoach_caldav::testing::FakeCalendar {
    use stagecoach_types::calendar::Calendar;
    let calendars = ["Tasks", "Waiting"].map(|id| Calendar {
        id: id.into(),
        name: id.into(),
        components: None,
        timezone: None,
    });
    stagecoach_caldav::testing::FakeCalendar::new(calendars.to_vec(), events)
}
/// A calendar that refuses every call, so a census cannot go unnoticed.
fn refusing() -> stagecoach_caldav::testing::FakeCalendar {
    let mut cal = lists(vec![]);
    cal.failing = true;
    cal
}
/// One mail in Inbox and a verdict for it, over the given calendar.
fn judged(
    mut cfg: Config,
    kind: Kind,
    m: Message,
    cal: stagecoach_caldav::testing::FakeCalendar,
) -> (Reducer, FakeMail, Message, Verdict) {
    let store = SqliteStore::in_memory().unwrap();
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
        mail_only: None,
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
    mail.move_mail(&mail.find(ARCHIVE, &key).unwrap().unwrap(), "Unconfigured")
        .unwrap();
    r.reduce(DomainEvent::MailMovedOrDeleted(key.clone()))
        .unwrap();
    assert_eq!(core.store().matters().unwrap()[0].matter.state, State::Open);
    mail.remove(&mail.find("Unconfigured", &key).unwrap().unwrap());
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

#[test]
fn disposable_mail_is_filed_without_consulting_the_calendar() {
    use stagecoach_types::calendar::*;
    // Promotions, newsletters and notices neither create a to-do nor join a matter: their
    // verdict is published and they are filed with the calendar never read. The fixture
    // refuses every call, so a census would fail the event.
    for kind in [Kind::OptionalReading, Kind::Reference] {
        let (r, mail, m, v) = judged(config(), kind, message("promo", &[]), refusing());
        apply_judgment(&r, m, &v);
        let store = r.core.store();
        assert!(mail.find(ARCHIVE, &v.key).unwrap().is_some(), "{kind:?}");
        assert_eq!(store.recent_moves(10).unwrap()[0].via, "watch");
        assert!(!reviews::pending(store).unwrap().contains(&v.key));
    }
    // A mail that could not be judged is published the same way and stays put.
    let (r, mail, m, mut v) = judged(
        config(),
        Kind::Reference,
        message("broken", &[]),
        refusing(),
    );
    v.body = VerdictBody::Unjudgeable {
        error: "unreadable".into(),
        fail_count: 1,
        retry_after: 0,
    };
    r.reduce(DomainEvent::MailJudged(Box::new((m, v.clone(), None))))
        .unwrap();
    assert_eq!(r.core.store().verdict(&v.key).unwrap(), Some(v.clone()));
    assert!(r
        .core
        .store()
        .pending_matter_inputs()
        .unwrap()
        .next()
        .is_none());
    assert!(mail.find(INBOX, &v.key).unwrap().is_some());
    assert!(mail.find(ARCHIVE, &v.key).unwrap().is_none());

    // Whatever needs the calendar does consult it, and here that fails the event before
    // anything is published: a step to create, an event candidate, a known thread, and a
    // to-do Stagecoach created earlier that no record has adopted yet.
    for case in ["step", "event", "thread", "card"] {
        let mut cfg = config();
        if case == "event" {
            cfg.calendar.as_mut().unwrap().event_calendar = Some("Events".into());
        }
        let parents: &[&str] = if matches!(case, "thread" | "card") {
            &["parent"]
        } else {
            &[]
        };
        let (r, _, m, mut v) = judged(cfg, Kind::UserAction, message("reply", parents), refusing());
        let store = r.core.store();
        if case != "step" {
            let VerdictBody::Judged { kind, events, .. } = &mut v.body else {
                unreachable!()
            };
            *kind = Kind::Reference;
            if case == "event" {
                events.push(MailEventCandidate {
                    title: "Dentist".into(),
                    start: "2030-01-01".into(),
                    end: None,
                    location: None,
                    confirmed: false,
                    has_attendees: false,
                    change_kind: EventChangeKind::Create,
                });
            }
        }
        if case == "thread" {
            let row = stagecoach_matters::live::new_record(
                todo("ask"),
                MatterKind::UserAction,
                vec![stagecoach_matters::MatterKey {
                    kind: stagecoach_matters::KeyKind::Mid,
                    value: "parent@example.test".into(),
                }],
            );
            store
                .publish_matter_census(std::slice::from_ref(&row), &["Tasks".into()].into())
                .unwrap();
        }
        if case == "card" {
            // The stored intent carries no source, so the fixture drops it too.
            let mut item = stagecoach_caldav::todo::todo(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:stagecoach-mail-parent@example.test\r\nSUMMARY:Card\r\nEND:VTODO\r\nEND:VCALENDAR\r\n",
                "Tasks",
                "card.ics",
                Some("UTC"),
            )
            .unwrap();
            item.source = None;
            let mut create = CalendarChange {
                matter_edit: false,
                matter_origin: None,
                transfer_matter: None,
                restore_origin: None,
                at: None,
                set_id: None,
                id: 0,
                calendar: "Tasks".into(),
                operation: "create".into(),
                before: None,
                proposed: Some(CalendarSnapshot {
                    event: item.clone(),
                    source: "BEGIN:VCALENDAR".into(),
                }),
                mutation: None,
                undo: None,
                reverses: None,
                undone_by: None,
                rejected: false,
            };
            create.id = store.begin_calendar(&create).unwrap();
            create.mutation = Some(CalendarMutation::Applied {
                object_id: "card.ics".into(),
                event: Some(item),
            });
            store.finish_calendar(&create).unwrap();
        }
        let refused = r
            .reduce(DomainEvent::MailJudged(Box::new((m, v.clone(), None))))
            .unwrap_err();
        assert!(
            refused.to_string().contains("fixture outage"),
            "{case}: {refused}"
        );
        assert_eq!(store.verdict(&v.key).unwrap(), None, "{case}");
        assert!(
            !store
                .recent_moves(10)
                .unwrap()
                .iter()
                .any(|m| m.key == v.key),
            "{case}"
        );
    }
}

#[test]
fn unlinked_calendar_and_mail_events_skip_the_census() {
    // Nothing in the store refers to these, so no census is taken: the refusing fixture
    // fails every event that still opened a session.
    let (r, mail, _, _) = judged(config(), Kind::Reference, message("x", &[]), refusing());
    let store = r.core.store();
    mail.insert(
        imap::parse(
            b"Message-ID: <unlinked@example.test>\r\nSubject: Test\r\n\r\nBody",
            ARCHIVE,
            7,
            true,
            false,
        )
        .unwrap(),
    );
    r.reduce(DomainEvent::MailMovedOrDeleted(MailKey(
        "unlinked@example.test".into(),
    )))
    .unwrap();
    r.reduce(DomainEvent::TodoDeletedOnPhone("unknown".into()))
        .unwrap();
    let reply = imap::parse(
        b"Message-ID: <reply@example.test>\r\nIn-Reply-To: <nobody@example.test>\r\nSubject: Re: Test\r\n\r\nBody",
        "Sent",
        1,
        true,
        false,
    )
    .unwrap();
    r.reduce(DomainEvent::SentMailObserved(Box::new(reply.clone())))
        .unwrap();
    // The sent header is cached; nothing else happened.
    assert!(store.sent_header(&reply.envelope.key).unwrap().is_some());
    assert!(store.matters().unwrap().is_empty());
    assert!(store.calendar_changes().unwrap().is_empty());

    // A sent reply into an open matter's thread is linked to it.
    let item = todo("step");
    let row = stagecoach_matters::live::new_record(
        item.clone(),
        MatterKind::UserAction,
        vec![stagecoach_matters::MatterKey {
            kind: stagecoach_matters::KeyKind::Mid,
            value: "ask@example.test".into(),
        }],
    );
    let (r, _, _, _) = judged(
        config(),
        Kind::Reference,
        message("x", &[]),
        lists(vec![item.clone()]),
    );
    let store = r.core.store();
    store
        .publish_matter_census(std::slice::from_ref(&row), &["Tasks".into()].into())
        .unwrap();
    let reply = imap::parse(
        b"Message-ID: <answer@example.test>\r\nIn-Reply-To: <ask@example.test>\r\nReferences: <ask@example.test>\r\nSubject: Re: Pay\r\n\r\nDone",
        "Sent",
        2,
        true,
        false,
    )
    .unwrap();
    r.reduce(DomainEvent::SentMailObserved(Box::new(reply)))
        .unwrap();
    let linked = store.matter(&item.uid).unwrap().unwrap();
    assert_eq!(linked.matter.mails.len(), 1);
    assert!(linked
        .matter
        .keys
        .iter()
        .any(|k| k.value == "answer@example.test"));
}

#[test]
fn flags_trigger_filing_of_a_stored_verdict_without_classification() {
    let (r, mail, mut m, v) = judgment(config(), Kind::Reference);
    m.envelope.flagged = true;
    m.envelope.seen = false;
    mail.insert(m.clone());
    apply_judgment(&r, m.clone(), &v);
    m.envelope.flagged = false;
    mail.insert(m.clone());
    r.reduce(DomainEvent::MailFlagsChanged(v.key.clone()))
        .unwrap();
    assert!(mail.find(INBOX, &v.key).unwrap().is_some());
    m.envelope.seen = true;
    mail.insert(m);
    r.reduce(DomainEvent::MailFlagsChanged(v.key.clone()))
        .unwrap();
    assert!(mail.find(ARCHIVE, &v.key).unwrap().is_some());
}

#[test]
fn mail_only_needs_no_calendar_or_matter_lists() {
    let mut cfg = config();
    cfg.calendar = None;
    cfg.matters.enabled = false;
    let (r, mail, m, v) = judgment(cfg, Kind::Reference);
    r.apply(
        DomainEvent::MailJudged(Box::new((m, v.clone(), None))),
        &mail,
        None,
    )
    .unwrap();
    assert!(mail.find(ARCHIVE, &v.key).unwrap().is_some());
    assert!(r.core.store().matter_inputs().unwrap().is_empty());
    assert_eq!(r.cfg.watch.classify_concurrency, 4);
}

#[tokio::test]
async fn classifier_pool_backpressures_bursts_without_blocking_publication() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    struct Probe {
        active: AtomicUsize,
        peak: Arc<AtomicUsize>,
        body: VerdictBody,
    }
    impl Judge for Probe {
        fn judge(
            &self,
            _: &Message,
            _: &[Correction],
        ) -> std::result::Result<VerdictBody, JudgeError> {
            let active = self.active.fetch_add(1, SeqCst) + 1;
            self.peak.fetch_max(active, SeqCst);
            std::thread::sleep(Duration::from_millis(5));
            self.active.fetch_sub(1, SeqCst);
            Ok(self.body.clone())
        }
        fn model(&self) -> String {
            "probe".into()
        }
        fn policy_hash(&self) -> String {
            "fixture".into()
        }
    }
    let mut cfg = config();
    cfg.watch.classify_concurrency = 2;
    let (r, _, _, v) = judgment(cfg, Kind::Reference);
    let peak = Arc::new(AtomicUsize::new(0));
    let classifier = Arc::new(Classifier {
        judge: Box::new(Probe {
            active: AtomicUsize::new(0),
            peak: peak.clone(),
            body: v.body,
        }),
        scorer: Box::new(crate::DisabledScorer),
    });
    let (tx, mut events) = mpsc::channel(1);
    let (input, jobs) = mpsc::channel(32);
    let pool = tokio::spawn(classifier_pool(r.cfg, r.core, tx, jobs, Some(classifier)));
    let producer = tokio::spawn(async move {
        for i in 0..80 {
            input
                .send(Box::new(message(&format!("burst-{i}"), &[])))
                .await
                .unwrap();
        }
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        for _ in 0..80 {
            let (event, ack) = events.recv().await.unwrap();
            assert!(matches!(event, DomainEvent::MailJudged(_)));
            ack.send(true).unwrap();
        }
        producer.await.unwrap();
        pool.await.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(peak.load(SeqCst), 2);
}
