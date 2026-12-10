use stagecoach_matters::*;
use stagecoach_types::{
    calendar::EventTime, Envelope, Kind, Location, MailKey, Message, Verdict, VerdictBody,
};

fn message(subject: &str) -> Message {
    Message {
        envelope: Envelope {
            key: MailKey("new@example.test".into()),
            at: Location {
                folder: "Inbox".into(),
                id: "1".into(),
            },
            from_name: String::new(),
            from_addr: "Ann@Example.Test".into(),
            date: "2026-11-24T12:00:00Z".into(),
            subject: subject.into(),
            seen: false,
            flagged: false,
            has_attachment: false,
        },
        body_text: String::new(),
        attachments: vec![],
        list_id: None,
        in_reply_to: Vec::new(),
        references: vec![],
    }
}
fn verdict(kind: Kind, step: &str, deadline: Option<&str>) -> Verdict {
    Verdict {
        key: MailKey("new@example.test".into()),
        model: "fixture".into(),
        policy: "p1".into(),
        score: None,
        at: 0,
        body: VerdictBody::Judged {
            kind,
            folder: None,
            content_class: "general".into(),
            suggest_delete: false,
            next_step: step.into(),
            deadline: deadline.map(String::from),
            events: vec![],
            attachment_unread: false,
        },
    }
}
fn context() -> Context {
    Context {
        today: "2026-12-28".parse().unwrap(),
        platform_mirror: false,
        quotes_owner: false,
    }
}
fn key(kind: KeyKind, value: &str) -> MatterKey {
    MatterKey {
        kind,
        value: value.into(),
    }
}
fn matter(kind: MatterKind, state: State) -> Matter {
    Matter {
        uid: "todo".into(),
        title: "Earlier task".into(),
        kind,
        state,
        keys: vec![key(KeyKind::Mid, "parent@x")],
        mails: vec![],
    }
}
fn reply() -> Message {
    let mut m = message("Reply");
    m.in_reply_to = vec![MailKey("parent@x".into())];
    m
}
fn prior_mail() -> LinkedMail {
    LinkedMail {
        key: MailKey("parent@x".into()),
        message_id: Some("parent@x".into()),
        ask: Some("Pay".into()),
        sender_domain: Some("example.test".into()),
        sent_at: Some("2026-11-23T12:00:00Z".parse().unwrap()),
    }
}

#[test]
fn mid_includes_own_parents_and_references_once_and_excludes_fallbacks() {
    let mut m = reply();
    m.references = vec![MailKey("<first@x>".into()), MailKey("parent@x".into())];
    let v = verdict(Kind::Reference, "", None);
    let expected = ["mid:new@example.test", "mid:parent@x", "mid:first@x"];
    assert_eq!(
        keys(&m, &v)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        expected
    );
    m.envelope.key = MailKey(format!("sha256:{}", "0".repeat(64)));
    assert_eq!(keys(&m, &v).len(), 2);
}
fn business(prefix: &str, valid: &str, short: &str) {
    for invalid in [short.to_owned(), format!("A{valid}"), format!("{valid}X")] {
        for (subject, step) in [(invalid.as_str(), ""), ("", invalid.as_str())] {
            let result = keys(&message(subject), &verdict(Kind::UserAction, step, None));
            assert_eq!(result, [key(KeyKind::Mid, "new@example.test")], "{invalid}");
        }
    }
    for (subject, step) in [(valid, short), (short, valid)] {
        let m = message(&format!("A{valid} {subject}"));
        let v = verdict(Kind::UserAction, &format!("{step} {valid}X"), None);
        let result: Vec<_> = keys(&m, &v)
            .into_iter()
            .filter(|k| k.kind != KeyKind::Mid)
            .map(|k| k.to_string())
            .collect();
        assert_eq!(result, [format!("{prefix}:{valid}")]);
    }
}
#[test]
fn order_key() {
    business("order", "123-1234567-7654321", "123-123456-7654321");
}
#[test]
fn ticket_key() {
    business("ticket", "PTN 123456", "PTN 1234");
}
#[test]
fn quote_key() {
    business("quote", "QTEN123456", "QTEN12345");
}
#[test]
fn request_key() {
    business("request", "REQ1234-12345", "REQ1234-123");
}

#[test]
fn survey_reminders_share_sender_and_closing_date_or_open() {
    let m = message("Reminder");
    for (deadline, date) in [
        (Some("2026-11-30T00:00:00+11:00"), "2026-11-30"),
        (None, "open"),
    ] {
        let v = verdict(
            Kind::UserAction,
            "Decide whether to take part in survey",
            deadline,
        );
        assert_eq!(
            keys(&m, &v)[1].to_string(),
            format!("survey:ann@example.test:{date}")
        );
    }
    let v = verdict(
        Kind::UserAction,
        "Do this: Decide whether to take part",
        None,
    );
    assert_eq!(keys(&m, &v).len(), 1);
}
#[test]
fn platform_mirror_neither_creates_nor_links() {
    let ctx = Context {
        platform_mirror: true,
        ..context()
    };
    let v = verdict(Kind::UserAction, "Review", None);
    assert_eq!(decide(&[], &reply(), &v, &ctx), Decision::Nothing);
    assert_eq!(
        decide(
            &[matter(MatterKind::Waiting, State::Done)],
            &reply(),
            &v,
            &ctx
        ),
        Decision::Nothing
    );
}
#[test]
fn rejudging_a_linked_mail_under_a_new_policy_changes_nothing() {
    let mut v = verdict(Kind::Waiting, "Wait", None);
    let mut task = matter(MatterKind::UserAction, State::Open);
    let mut old = prior_mail();
    old.key = reply().envelope.key;
    task.mails.push(old);
    v.policy = "revised".into();
    assert_eq!(
        decide(&[task.clone()], &reply(), &v, &context()),
        Decision::Nothing
    );
    task.mails[0].key = MailKey("other-source".into());
    task.mails[0].message_id = Some(reply().envelope.key.0);
    assert_eq!(decide(&[task], &reply(), &v, &context()), Decision::Nothing);
}
#[test]
fn new_action_updates_turn_step_and_due_and_claims_new_keys() {
    let v = verdict(Kind::UserAction, "Sign QTEN123456", Some("2026-11-30"));
    let Decision::Link(link) = decide(
        &[matter(MatterKind::Waiting, State::Open)],
        &reply(),
        &v,
        &context(),
    ) else {
        panic!()
    };
    assert_eq!(
        link.changes,
        Changes {
            kind: Some(MatterKind::UserAction),
            next_step: Some("Sign QTEN123456".into()),
            due: Some(EventTime::Date("2026-11-30".into()))
        }
    );
    assert_eq!(
        link.new_keys,
        [
            key(KeyKind::Mid, "new@example.test"),
            key(KeyKind::Quote, "QTEN123456")
        ]
    );
}
#[test]
fn unreadable_due_keeps_existing_due() {
    for bad in [
        "2026-02-30",
        "soon",
        "2026-11-30T09:00:00",
        "2026-11-30 09:00:00Z",
    ] {
        let Decision::Link(link) = decide(
            &[matter(MatterKind::UserAction, State::Open)],
            &reply(),
            &verdict(Kind::UserAction, "Pay", Some(bad)),
            &context(),
        ) else {
            panic!()
        };
        assert_eq!(link.changes.due, None);
        assert_eq!(link.changes.next_step.as_deref(), Some("Pay"));
    }
}
#[test]
fn waiting_on_owner_action_asks_before_changing_turn() {
    let Decision::Ask { link, question } = decide(
        &[matter(MatterKind::UserAction, State::Open)],
        &reply(),
        &verdict(Kind::Waiting, "Wait", None),
        &context(),
    ) else {
        panic!()
    };
    assert_eq!(link.changes, Changes::default());
    assert_eq!(question, "Is your step done? Then I'll move it to waiting.");
}
#[test]
fn business_and_thread_keys_identifying_different_matters_defer() {
    let mut other = matter(MatterKind::Waiting, State::Open);
    other.uid = "second".into();
    other.keys = vec![key(KeyKind::Order, "123-1234567-1234567")];
    let mut m = reply();
    m.envelope.subject = "123-1234567-1234567".into();
    let Decision::Ambiguous(ids) = decide(
        &[other, matter(MatterKind::UserAction, State::Open)],
        &m,
        &verdict(Kind::Reference, "", None),
        &context(),
    ) else {
        panic!()
    };
    assert_eq!(ids, ["second", "todo"]);
}

#[test]
fn older_ask_links_as_news() {
    let mut task = matter(MatterKind::Waiting, State::Open);
    task.mails.push(prior_mail());
    let mut m = reply();
    m.envelope.date = "2026-11-23T19:00:00+11:00".into();
    for state in [State::Open, State::Done] {
        task.state = state;
        let Decision::Link(link) = decide(
            std::slice::from_ref(&task),
            &m,
            &verdict(Kind::UserAction, "Earlier", None),
            &context(),
        ) else {
            panic!()
        };
        assert_eq!(link.changes, Changes::default());
    }
}
#[test]
fn done_reopens_then_applies_the_normal_link_rules() {
    let v = verdict(Kind::UserAction, "Sign", None);
    let Decision::ReopenThenLink { link, question } = decide(
        &[matter(MatterKind::UserAction, State::Done)],
        &reply(),
        &v,
        &context(),
    ) else {
        panic!()
    };
    assert!(question.is_none());
    assert_eq!(link.changes.next_step.as_deref(), Some("Sign"));
    for kind in [Kind::Reference, Kind::OptionalReading, Kind::Waiting] {
        assert!(matches!(
            decide(
                &[matter(MatterKind::UserAction, State::Done)],
                &reply(),
                &verdict(kind, "", None),
                &context()
            ),
            Decision::Link(_)
        ));
    }
    assert_eq!(
        decide(
            &[matter(MatterKind::UserAction, State::Cancelled)],
            &reply(),
            &v,
            &context()
        ),
        Decision::Nothing
    );
}
#[test]
fn new_action_uses_subject_step_and_due_and_only_names_related_open_matters() {
    let mut task = matter(MatterKind::UserAction, State::Open);
    task.mails.push(prior_mail());
    let mut done = task.clone();
    done.state = State::Done;
    done.title = "Closed".into();
    let mut unrelated = task.clone();
    unrelated.title = "Other sender".into();
    unrelated.mails[0].sender_domain = Some("other.test".into());
    let m = message(&"界".repeat(125));
    let v = verdict(Kind::UserAction, "Sign", Some("2026-11-30T10:00:00+11:00"));
    let Decision::Create {
        kind,
        title,
        description,
        due,
        mail,
        keys,
    } = decide(&[done, unrelated, task], &m, &v, &context())
    else {
        panic!()
    };
    assert_eq!(kind, MatterKind::UserAction);
    assert_eq!(title, "界".repeat(120));
    assert_eq!(description, "Sign\n\nPossibly related: Earlier task");
    assert_eq!(
        due,
        Some(EventTime::DateTime("2026-11-30T10:00:00+11:00".into()))
    );
    assert_eq!(mail.ask.as_deref(), Some("Sign"));
    assert_eq!(keys, [key(KeyKind::Mid, "new@example.test")]);
}
#[test]
fn waiting_creation_is_undated() {
    let v = verdict(Kind::Waiting, "Wait for receipt", Some("2001-01-01"));
    let Decision::Create {
        kind,
        due,
        description,
        ..
    } = decide(&[], &message("Receipt"), &v, &context())
    else {
        panic!()
    };
    assert_eq!(kind, MatterKind::Waiting);
    assert_eq!(due, None);
    assert_eq!(description, "Wait for receipt");
}
#[test]
fn unmatched_news_and_unjudgeable_mail_do_nothing() {
    for kind in [Kind::Reference, Kind::OptionalReading] {
        assert_eq!(
            decide(&[], &reply(), &verdict(kind, "", None), &context()),
            Decision::Nothing
        );
    }
    let mut v = verdict(Kind::UserAction, "Pay", None);
    v.body = VerdictBody::Unjudgeable {
        error: "bad".into(),
        fail_count: 1,
        retry_after: 1,
    };
    assert_eq!(
        decide(
            &[matter(MatterKind::Waiting, State::Open)],
            &reply(),
            &v,
            &context()
        ),
        Decision::Nothing
    );
}
#[test]
fn quoted_owner_reply_asks_on_owner_action_only() {
    let ctx = Context {
        quotes_owner: true,
        ..context()
    };
    let v = verdict(Kind::Reference, "", None);
    let Decision::Ask { link, question } = decide(
        &[matter(MatterKind::UserAction, State::Open)],
        &reply(),
        &v,
        &ctx,
    ) else {
        panic!()
    };
    assert_eq!(link.changes, Changes::default());
    assert_eq!(question, "You replied: is this step done?");
    assert!(matches!(
        decide(
            &[matter(MatterKind::Waiting, State::Open)],
            &reply(),
            &v,
            &ctx
        ),
        Decision::Link(_)
    ));
}

#[test]
fn open_and_completed_candidates_defer_together() {
    let mut open = matter(MatterKind::UserAction, State::Open);
    open.keys = vec![key(KeyKind::Quote, "QTEN123456")];
    let mut done = matter(MatterKind::UserAction, State::Done);
    done.uid = "done".into();
    let mut message = reply();
    message.envelope.subject = "Re: QTEN123456".into();
    let Decision::Ambiguous(ids) = decide(
        &[done, open],
        &message,
        &verdict(Kind::Reference, "", None),
        &context(),
    ) else {
        panic!()
    };
    assert_eq!(ids, ["done", "todo"]);
}

#[test]
fn news_with_a_reading_suggestion_cannot_supersede_an_ask() {
    let mut task = matter(MatterKind::Waiting, State::Open);
    let Decision::Link(news) = decide(
        std::slice::from_ref(&task),
        &reply(),
        &verdict(Kind::OptionalReading, "Read when convenient", None),
        &context(),
    ) else {
        panic!()
    };
    assert_eq!(news.mail.ask, None);
    task.mails.push(news.mail);
    let mut action = reply();
    action.envelope.key = MailKey("ask@example.test".into());
    action.envelope.date = "2026-11-20T12:00:00Z".into();
    let Decision::Link(link) = decide(
        &[task],
        &action,
        &verdict(Kind::UserAction, "Sign", None),
        &context(),
    ) else {
        panic!()
    };
    assert_eq!(link.changes.kind, Some(MatterKind::UserAction));
}

#[test]
fn older_action_cannot_replace_a_newer_empty_step_ask() {
    let mut task = matter(MatterKind::UserAction, State::Open);
    let Decision::Link(newer) = decide(
        std::slice::from_ref(&task),
        &reply(),
        &verdict(Kind::UserAction, "", Some("2026-12-12")),
        &context(),
    ) else {
        panic!()
    };
    assert_eq!(
        newer.changes,
        Changes {
            due: Some(EventTime::Date("2026-12-12".into())),
            ..Changes::default()
        }
    );
    assert_eq!(newer.mail.ask.as_deref(), Some(""));
    task.mails.push(newer.mail);
    let mut older = reply();
    older.envelope.key = MailKey("older@x".into());
    older.envelope.date = "2026-11-10T12:00:00Z".into();
    let mut v = verdict(Kind::UserAction, "Older", Some("2026-11-11"));
    v.key = older.envelope.key.clone();
    let Decision::Link(link) = decide(&[task], &older, &v, &context()) else {
        panic!()
    };
    assert_eq!(link.changes, Changes::default());
}

#[test]
fn undated_action_links_without_replacing_a_dated_ask() {
    let mut task = matter(MatterKind::Waiting, State::Open);
    task.mails.push(prior_mail());
    let mut m = reply();
    m.envelope.date.clear();
    let Decision::Link(link) = decide(
        &[task],
        &m,
        &verdict(Kind::UserAction, "Review", Some("2026-12-12")),
        &context(),
    ) else {
        panic!()
    };
    assert_eq!(link.changes, Changes::default());
}

#[test]
fn current_action_without_step_or_deadline_changes_only_the_turn() {
    let mut task = matter(MatterKind::Waiting, State::Open);
    task.mails.push(prior_mail());
    let Decision::Link(link) = decide(
        &[task],
        &reply(),
        &verdict(Kind::UserAction, "", None),
        &context(),
    ) else {
        panic!()
    };
    assert_eq!(
        link.changes,
        Changes {
            kind: Some(MatterKind::UserAction),
            ..Changes::default()
        }
    );
}

#[test]
fn ambiguous_parents_defer_in_either_order() {
    let first = matter(MatterKind::Waiting, State::Open);
    let mut second = first.clone();
    second.uid = "second".into();
    second.keys = vec![key(KeyKind::Mid, "other@x")];
    let tasks = [first, second];
    let mut m = reply();
    m.in_reply_to.push(MailKey("other@x".into()));
    for _ in 0..2 {
        let Decision::Ambiguous(ids) =
            decide(&tasks, &m, &verdict(Kind::Reference, "", None), &context())
        else {
            panic!()
        };
        assert_eq!(ids, ["todo", "second"]);
        m.in_reply_to.reverse();
    }
}
