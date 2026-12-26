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
fn context_with(platform_mirror: bool, quotes_owner: bool) -> Context {
    Context {
        platform_mirror,
        quotes_owner,
        ..context()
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
fn link(task: &Matter, m: &Message, v: &Verdict, ctx: &Context) -> Link {
    let Decision::Link(link) = decide(std::slice::from_ref(task), m, v, ctx) else {
        panic!("{:?}", decide(std::slice::from_ref(task), m, v, ctx))
    };
    link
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
    let remaining: Vec<_> = keys(&m, &v).iter().map(ToString::to_string).collect();
    assert_eq!(
        remaining,
        ["mid:parent@x", "mid:first@x"],
        "a content-hash fallback is not an identity; the parents stay"
    );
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
/// Every business identifier is matched whole, in the subject or the step alike.
#[test]
fn business_ids_match_exact_boundaries_in_subject_and_step() {
    for (prefix, valid, short) in [
        ("order", "123-1234567-7654321", "123-123456-7654321"),
        ("ticket", "PTN 123456", "PTN 1234"),
        ("quote", "QTEN123456", "QTEN12345"),
        ("request", "REQ1234-12345", "REQ1234-123"),
    ] {
        business(prefix, valid, short);
    }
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

/// Nothing is created, linked or asked for mail the platform already mirrors, mail that
/// matches no matter or cannot be judged, and a mail already linked under another policy.
#[test]
fn nothing_for_mirror_unmatched_unjudgeable_or_already_linked_mail() {
    let mut unjudgeable = verdict(Kind::UserAction, "Pay", None);
    unjudgeable.body = VerdictBody::Unjudgeable {
        error: "bad".into(),
        fail_count: 1,
        retry_after: 1,
    };
    let mut revised = verdict(Kind::Waiting, "Wait", None);
    revised.policy = "revised".into();
    let mut linked = matter(MatterKind::UserAction, State::Open);
    linked.mails.push(LinkedMail {
        key: reply().envelope.key,
        ..prior_mail()
    });
    let mut same_message_id = linked.clone();
    same_message_id.mails[0].key = MailKey("other-source".into());
    same_message_id.mails[0].message_id = Some(reply().envelope.key.0);
    let review = verdict(Kind::UserAction, "Review", None);
    for (name, matters, v, ctx) in [
        (
            "platform mirror without a matter",
            vec![],
            review.clone(),
            context_with(true, false),
        ),
        (
            "platform mirror with a matter",
            vec![matter(MatterKind::Waiting, State::Done)],
            review,
            context_with(true, false),
        ),
        (
            "unmatched reference",
            vec![],
            verdict(Kind::Reference, "", None),
            context(),
        ),
        (
            "unmatched reading suggestion",
            vec![],
            verdict(Kind::OptionalReading, "", None),
            context(),
        ),
        (
            "unjudgeable mail",
            vec![matter(MatterKind::Waiting, State::Open)],
            unjudgeable,
            context(),
        ),
        (
            "linked mail rejudged under a new policy",
            vec![linked],
            revised.clone(),
            context(),
        ),
        (
            "linked message-id rejudged under a new policy",
            vec![same_message_id],
            revised,
            context(),
        ),
    ] {
        assert_eq!(
            decide(&matters, &reply(), &v, &ctx),
            Decision::Nothing,
            "{name}"
        );
    }
}

/// A current action supplies the step and due; an unreadable or absent due keeps the
/// existing one, and only the explicit action changes whose turn it is.
#[test]
fn link_changes_follow_the_step_and_due_and_claim_new_keys() {
    let mut with_ask = matter(MatterKind::Waiting, State::Open);
    with_ask.mails.push(prior_mail());
    let own_key = [key(KeyKind::Mid, "new@example.test")];
    let mut rows = vec![
        (
            "dated action turns a waiting matter",
            matter(MatterKind::Waiting, State::Open),
            "Sign QTEN123456",
            "2026-11-30",
            Changes {
                kind: Some(MatterKind::UserAction),
                next_step: Some("Sign QTEN123456".into()),
                due: Some(EventTime::Date("2026-11-30".into())),
            },
            vec![
                key(KeyKind::Mid, "new@example.test"),
                key(KeyKind::Quote, "QTEN123456"),
            ],
        ),
        (
            "undated action only turns the matter",
            with_ask,
            "",
            "",
            Changes {
                kind: Some(MatterKind::UserAction),
                ..Changes::default()
            },
            own_key.to_vec(),
        ),
    ];
    for bad in [
        "2026-02-30",
        "soon",
        "2026-11-30T09:00:00",
        "2026-11-30 09:00:00Z",
    ] {
        rows.push((
            bad,
            matter(MatterKind::UserAction, State::Open),
            "Pay",
            bad,
            Changes {
                next_step: Some("Pay".into()),
                ..Changes::default()
            },
            own_key.to_vec(),
        ));
    }
    for (name, task, step, deadline, changes, new_keys) in rows {
        let found = link(
            &task,
            &reply(),
            &verdict(
                Kind::UserAction,
                step,
                Some(deadline).filter(|d| !d.is_empty()),
            ),
            &context(),
        );
        assert_eq!(found.changes, changes, "{name}");
        assert_eq!(found.new_keys, new_keys, "{name}");
    }
}

/// Changing the turn of the owner's action asks first, with the question for the trigger;
/// the same mail to a waiting matter only links.
#[test]
fn owner_turn_changes_ask_before_linking() {
    for (kind, quotes_owner, incoming, step, question) in [
        (
            MatterKind::UserAction,
            false,
            Kind::Waiting,
            "Wait",
            Some("Is your step done? Then I'll move it to waiting."),
        ),
        (
            MatterKind::UserAction,
            true,
            Kind::Reference,
            "",
            Some("You replied: is this step done?"),
        ),
        (MatterKind::Waiting, true, Kind::Reference, "", None),
    ] {
        let decision = decide(
            &[matter(kind, State::Open)],
            &reply(),
            &verdict(incoming, step, None),
            &context_with(false, quotes_owner),
        );
        match (decision, question) {
            (
                Decision::Ask {
                    link,
                    question: asked,
                },
                Some(expected),
            ) => {
                assert_eq!(asked, expected);
                assert_eq!(link.changes, Changes::default());
            }
            (Decision::Link(_), None) => {}
            (other, _) => panic!("{other:?}"),
        }
    }
}

/// Matters matched through different keys defer together, naming every candidate in the
/// order stored regardless of how the parents are listed.
#[test]
fn ambiguous_candidates_defer_with_stable_uid_order() {
    let mut threaded = matter(MatterKind::Waiting, State::Open);
    threaded.uid = "second".into();
    threaded.keys = vec![key(KeyKind::Order, "123-1234567-1234567")];
    let mut business = reply();
    business.envelope.subject = "123-1234567-1234567".into();
    let mut quoted = matter(MatterKind::UserAction, State::Open);
    quoted.keys = vec![key(KeyKind::Quote, "QTEN123456")];
    let mut done = matter(MatterKind::UserAction, State::Done);
    done.uid = "done".into();
    let mut quoted_reply = reply();
    quoted_reply.envelope.subject = "Re: QTEN123456".into();
    let mut other_parent = matter(MatterKind::Waiting, State::Open);
    other_parent.uid = "second".into();
    other_parent.keys = vec![key(KeyKind::Mid, "other@x")];
    let mut two_parents = reply();
    two_parents.in_reply_to.push(MailKey("other@x".into()));
    for (name, tasks, mut m, ids, reverse) in [
        (
            "business key and thread",
            vec![threaded, matter(MatterKind::UserAction, State::Open)],
            business,
            ["second", "todo"],
            false,
        ),
        (
            "open and done copies",
            vec![done, quoted],
            quoted_reply,
            ["done", "todo"],
            false,
        ),
        (
            "two parents",
            vec![matter(MatterKind::Waiting, State::Open), other_parent],
            two_parents,
            ["todo", "second"],
            true,
        ),
    ] {
        for _ in 0..1 + usize::from(reverse) {
            let Decision::Ambiguous(found) =
                decide(&tasks, &m, &verdict(Kind::Reference, "", None), &context())
            else {
                panic!("{name}")
            };
            assert_eq!(found, ids, "{name}");
            if reverse {
                m.in_reply_to.reverse();
            }
        }
    }
}

/// Mail older than the latest ask, or without a date, links as news and never replaces it.
#[test]
fn older_or_undated_mail_links_without_replacing_the_ask() {
    let mut task = matter(MatterKind::Waiting, State::Open);
    task.mails.push(prior_mail());
    for (state, date, step, deadline) in [
        (State::Open, "2026-11-23T19:00:00+11:00", "Earlier", None),
        (State::Done, "2026-11-23T19:00:00+11:00", "Earlier", None),
        (State::Open, "", "Review", Some("2026-12-12")),
    ] {
        task.state = state;
        let mut m = reply();
        m.envelope.date = date.into();
        let found = link(
            &task,
            &m,
            &verdict(Kind::UserAction, step, deadline),
            &context(),
        );
        assert_eq!(found.changes, Changes::default(), "{state:?} {date:?}");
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

/// A new matter takes its title, step and due from the mail; the description names only
/// related open matters, and a waiting matter is never dated.
#[test]
fn creation_uses_subject_step_due_and_only_names_related_open_matters() {
    let mut task = matter(MatterKind::UserAction, State::Open);
    task.mails.push(prior_mail());
    let mut done = task.clone();
    done.state = State::Done;
    done.title = "Closed".into();
    let mut unrelated = task.clone();
    unrelated.title = "Other sender".into();
    unrelated.mails[0].sender_domain = Some("other.test".into());
    let long = message(&"界".repeat(125));
    for (name, matters, m, kind, step, deadline) in [
        (
            "dated action",
            vec![done, unrelated, task],
            long,
            Kind::UserAction,
            "Sign",
            Some("2026-11-30T10:00:00+11:00"),
        ),
        (
            "waiting",
            vec![],
            message("Receipt"),
            Kind::Waiting,
            "Wait for receipt",
            Some("2001-01-01"),
        ),
    ] {
        let Decision::Create {
            kind: made,
            title,
            description,
            due,
            mail,
            keys,
        } = decide(&matters, &m, &verdict(kind, step, deadline), &context())
        else {
            panic!("{name}")
        };
        let (expected_kind, expected_title, expected_description, expected_due) = match name {
            "dated action" => (
                MatterKind::UserAction,
                "界".repeat(120),
                "Sign\n\nPossibly related: Earlier task".to_owned(),
                Some(EventTime::DateTime("2026-11-30T10:00:00+11:00".into())),
            ),
            _ => (
                MatterKind::Waiting,
                "Receipt".into(),
                "Wait for receipt".into(),
                None,
            ),
        };
        assert_eq!(made, expected_kind, "{name}");
        assert_eq!(title, expected_title, "{name}");
        assert_eq!(description, expected_description, "{name}");
        assert_eq!(due, expected_due, "{name}");
        assert_eq!(mail.ask.as_deref(), Some(step), "{name}");
        assert_eq!(keys, [key(KeyKind::Mid, "new@example.test")], "{name}");
    }
}

/// A reading suggestion is news, so a later action still becomes the ask; an action older
/// than the ask cannot replace it.
#[test]
fn older_actions_and_reading_suggestions_cannot_supersede_an_ask() {
    for (kind, first, first_changes, ask, second, whole) in [
        (
            MatterKind::Waiting,
            (
                Kind::OptionalReading,
                "Read when convenient",
                None,
                "2026-11-24T12:00:00Z",
            ),
            Changes::default(),
            None,
            (Kind::UserAction, "Sign", None, "2026-11-20T12:00:00Z"),
            None,
        ),
        (
            MatterKind::UserAction,
            (
                Kind::UserAction,
                "",
                Some("2026-12-12"),
                "2026-11-24T12:00:00Z",
            ),
            Changes {
                due: Some(EventTime::Date("2026-12-12".into())),
                ..Changes::default()
            },
            Some(""),
            (
                Kind::UserAction,
                "Older",
                Some("2026-11-11"),
                "2026-11-10T12:00:00Z",
            ),
            Some(Changes::default()),
        ),
    ] {
        let mut task = matter(kind, State::Open);
        let first_mail = reply();
        let first_link = link(
            &task,
            &first_mail,
            &verdict(first.0, first.1, first.2),
            &context(),
        );
        assert_eq!(first_link.changes, first_changes);
        assert_eq!(first_link.mail.ask.as_deref(), ask);
        task.mails.push(first_link.mail);
        let mut later = reply();
        later.envelope.key = MailKey("later@x".into());
        later.envelope.date = second.3.into();
        let mut v = verdict(second.0, second.1, second.2);
        v.key = later.envelope.key.clone();
        let changes = link(&task, &later, &v, &context()).changes;
        match whole {
            Some(expected) => assert_eq!(changes, expected),
            None => assert_eq!(changes.kind, Some(MatterKind::UserAction)),
        }
    }
}

#[test]
fn ticket_without_thread_headers_links_existing_matter() {
    for ticket in ["INC0686961", "CS1020403"] {
        let first = message(ticket);
        let mut second = message(&format!("Update {ticket}"));
        second.envelope.key = MailKey("second@x".into());
        let mut existing = matter(MatterKind::UserAction, State::Open);
        let v = verdict(Kind::UserAction, "Check ticket", None);
        existing.keys = keys(&first, &v);
        assert_eq!(link(&existing, &second, &v, &context()).uid, "todo");
    }
}
