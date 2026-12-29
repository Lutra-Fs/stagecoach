use stagecoach_sync::rules::{decide, Input};
use stagecoach_types::*;

fn verdict(kind: Kind, folder: Option<&str>, unread: bool) -> VerdictBody {
    VerdictBody::Judged {
        kind,
        folder: folder.map(str::to_owned),
        content_class: "voucher".into(),
        suggest_delete: true,
        next_step: String::new(),
        deadline: None,
        events: vec![],
        attachment_unread: unread,
    }
}
fn scope() -> AutoMove {
    AutoMove {
        allow_unread_attachments_for_folders: vec![],
        folders: vec!["Finance".into()],
        classes: vec!["voucher".into()],
        allow_trash: false,
        require_seen: false, // Explicit legacy scope; production defaults require seen mail.
        score_low: 0.3,
        score_high: 0.7,
    }
}
#[test]
fn legacy_rules_table() {
    use Kind::*;
    use StayReason::*;
    let stay = |reason| Decision::Stay { reason };
    let archive = Decision::Move { to: ARCHIVE.into() };
    // Legacy None scores represent an enabled but failing scorer.
    let cases = [
        (
            Some(Reference),
            None,
            Score::Ok(0.1),
            true,
            true,
            true,
            stay(Flagged),
        ),
        (
            Some(Reference),
            None,
            Score::Ok(0.1),
            true,
            false,
            true,
            Decision::HandsOff,
        ),
        (
            None,
            None,
            Score::Ok(0.1),
            true,
            false,
            false,
            stay(Unjudged),
        ),
        (
            Some(UserAction),
            None,
            Score::Ok(0.0),
            true,
            false,
            false,
            stay(Todo),
        ),
        (
            Some(Kind::Waiting),
            None,
            Score::Ok(0.0),
            true,
            false,
            false,
            stay(StayReason::Waiting),
        ),
        (
            Some(Reference),
            None,
            Score::Ok(0.7),
            true,
            false,
            false,
            stay(MaybeTodo),
        ),
        (
            Some(Reference),
            None,
            Score::Ok(0.3),
            true,
            false,
            false,
            stay(Unsure),
        ),
        (
            Some(Reference),
            None,
            Score::Ok(0.69),
            true,
            false,
            false,
            stay(Unsure),
        ),
        (
            Some(Reference),
            None,
            Score::Failing,
            true,
            false,
            false,
            stay(Unsure),
        ),
        (
            Some(OptionalReading),
            None,
            Score::Ok(0.1),
            false,
            false,
            false,
            // Unread optional reading files like any other mail once `require_seen` is false.
            archive.clone(),
        ),
        (
            Some(OptionalReading),
            None,
            Score::Ok(0.1),
            true,
            false,
            false,
            archive.clone(),
        ),
        (
            Some(Reference),
            None,
            Score::Ok(0.1),
            false,
            false,
            false,
            archive.clone(),
        ),
        (
            Some(Reference),
            Some("Finance"),
            Score::Ok(0.1),
            true,
            false,
            false,
            Decision::Move {
                to: "Finance".into(),
            },
        ),
        (
            Some(Reference),
            None,
            Score::Ok(0.29),
            true,
            false,
            false,
            archive.clone(),
        ),
        (
            Some(Reference),
            Some("Bogus"),
            Score::Ok(0.1),
            true,
            false,
            false,
            archive,
        ),
    ];
    for (index, (kind, folder, score, seen, flagged, hands_off, expected)) in
        cases.into_iter().enumerate()
    {
        let body = kind.map(|k| verdict(k, folder, false));
        assert_eq!(
            decide(Input {
                flagged,
                hands_off,
                event_review: false,
                seen,
                verdict: body.as_ref(),
                score,
                auto_move: &scope()
            }),
            expected,
            "legacy row {index}"
        );
    }
}
#[test]
fn unread_optional_reading_stays_only_while_seen_mail_is_required() {
    let body = verdict(Kind::OptionalReading, Some("Finance"), false);
    let decide_unseen = |auto_move: &AutoMove| {
        decide(Input {
            flagged: false,
            hands_off: false,
            event_review: false,
            seen: false,
            verdict: Some(&body),
            score: Score::Disabled,
            auto_move,
        })
    };
    // The default scope requires seen mail: unread optional reading stays, named as such.
    let strict = AutoMove {
        classes: vec!["voucher".into()],
        allow_unread_attachments_for_folders: vec![],
        folders: vec!["Finance".into()],
        ..AutoMove::default()
    };
    assert_eq!(
        decide_unseen(&strict),
        Decision::Stay {
            reason: StayReason::UnreadOptional
        }
    );
    // `require_seen = false` is explicit: the class scope alone decides, and a configured
    // folder is honored for unread optional reading exactly as for seen mail.
    let relaxed = AutoMove {
        require_seen: false,
        ..strict.clone()
    };
    assert_eq!(
        decide_unseen(&relaxed),
        Decision::Move {
            to: "Finance".into()
        }
    );
    // …but the class scope still applies: out of scope stays out of scope.
    let out_of_scope = AutoMove {
        classes: vec!["receipt".into()],
        ..relaxed.clone()
    };
    assert_eq!(
        decide_unseen(&out_of_scope),
        Decision::Stay {
            reason: StayReason::OutOfScope
        }
    );
}
#[test]
fn new_safety_rules_and_precedence() {
    let config = scope();
    let body = verdict(Kind::Reference, Some("Finance"), true);
    let mut input = Input {
        flagged: false,
        hands_off: false,
        event_review: false,
        seen: true,
        verdict: Some(&body),
        score: Score::Failing,
        auto_move: &config,
    };
    assert_eq!(
        decide(input),
        Decision::Stay {
            reason: StayReason::AttachmentUnread
        }
    );
    let body = verdict(Kind::Reference, None, false);
    input = Input {
        flagged: false,
        hands_off: false,
        event_review: false,
        seen: true,
        verdict: Some(&body),
        score: Score::Disabled,
        auto_move: &config,
    };
    assert_eq!(decide(input), Decision::Move { to: ARCHIVE.into() });
    let mut empty = scope();
    empty.classes.clear();
    assert_eq!(
        decide(Input {
            flagged: false,
            hands_off: false,
            event_review: false,
            seen: true,
            verdict: Some(&body),
            score: Score::Ok(0.0),
            auto_move: &empty
        }),
        Decision::Stay {
            reason: StayReason::OutOfScope
        }
    );
    let bad = VerdictBody::Unjudgeable {
        error: "bad".into(),
        fail_count: 1,
        retry_after: 0,
    };
    assert_eq!(
        decide(Input {
            flagged: false,
            hands_off: false,
            event_review: false,
            seen: true,
            verdict: Some(&bad),
            score: Score::Failing,
            auto_move: &scope()
        }),
        Decision::Stay {
            reason: StayReason::Unjudged
        }
    );
}
#[test]
fn malformed_scores_fail_closed() {
    let body = verdict(Kind::Reference, None, false);
    for score in [f32::NAN, f32::INFINITY, -0.1, 1.1] {
        assert_eq!(
            decide(Input {
                flagged: false,
                hands_off: false,
                event_review: false,
                seen: true,
                verdict: Some(&body),
                score: Score::Ok(score),
                auto_move: &scope()
            }),
            Decision::Stay {
                reason: StayReason::Unsure
            }
        );
    }
}

#[test]
fn default_scope_requires_seen_promotions_with_or_without_scorer() {
    let default = AutoMove::default();
    let mut body = verdict(Kind::Reference, None, false);
    if let VerdictBody::Judged { content_class, .. } = &mut body {
        *content_class = "merchant_promotion".into();
    }
    for score in [Score::Disabled, Score::Ok(0.0)] {
        for seen in [true, false] {
            assert_eq!(
                decide(Input {
                    flagged: false,
                    hands_off: false,
                    event_review: false,
                    seen,
                    verdict: Some(&body),
                    score,
                    auto_move: &default,
                }),
                if seen {
                    Decision::Move { to: ARCHIVE.into() }
                } else {
                    Decision::Stay {
                        reason: StayReason::OutOfScope,
                    }
                }
            );
        }
    }
    let expanded = AutoMove {
        require_seen: false,
        ..default
    };
    assert_eq!(
        decide(Input {
            flagged: false,
            hands_off: false,
            event_review: false,
            seen: false,
            verdict: Some(&body),
            score: Score::Disabled,
            auto_move: &expanded,
        }),
        Decision::Move { to: ARCHIVE.into() }
    );
}

#[test]
fn trash_requires_explicit_authorization_and_all_local_guards() {
    let event = MailEventCandidate {
        title: "Visit".into(),
        start: "2026-12-11".into(),
        end: None,
        location: None,
        confirmed: true,
        has_attendees: false,
        change_kind: EventChangeKind::Create,
    };
    for veto in [
        "none",
        "disabled",
        "flagged",
        "hands_off",
        "attachment",
        "action",
        "waiting",
        "folder",
        "event",
        "score",
        "failed_score",
        "class",
        "seen",
        "suggestion",
    ] {
        let mut policy = scope();
        policy.require_seen = true;
        policy.allow_trash = veto != "disabled";
        let mut v = verdict(Kind::OptionalReading, None, false);
        let VerdictBody::Judged {
            kind,
            folder,
            attachment_unread,
            suggest_delete,
            events,
            content_class,
            ..
        } = &mut v
        else {
            panic!()
        };
        match veto {
            "action" => *kind = Kind::UserAction,
            "waiting" => *kind = Kind::Waiting,
            "folder" => *folder = Some("Finance".into()),
            "event" => events.push(event.clone()),
            "attachment" => *attachment_unread = true,
            "suggestion" => *suggest_delete = false,
            "class" => *content_class = "general".into(),
            _ => {}
        }
        let decision = decide(Input {
            flagged: veto == "flagged",
            hands_off: veto == "hands_off",
            event_review: false,
            seen: veto != "seen",
            verdict: Some(&v),
            score: match veto {
                "score" => Score::Ok(policy.score_low),
                "failed_score" => Score::Failing,
                _ => Score::Disabled,
            },
            auto_move: &policy,
        });
        assert_eq!(
            decision == Decision::Move { to: TRASH.into() },
            veto == "none",
            "{veto}"
        );
    }
}

/// A pending event review keeps the mail where it is, whatever else would authorize a move:
/// filing the mail would file the question its candidate asks.
#[test]
fn a_pending_event_review_keeps_the_mail_in_place_even_from_trash() {
    let mut policy = scope();
    policy.allow_trash = true;
    let body = verdict(Kind::OptionalReading, None, false);
    let input = |event_review| Input {
        flagged: false,
        hands_off: false,
        event_review,
        seen: true,
        verdict: Some(&body),
        score: Score::Disabled,
        auto_move: &policy,
    };
    assert_eq!(
        decide(input(true)),
        Decision::Stay {
            reason: StayReason::EventReview
        }
    );
    assert_eq!(decide(input(false)), Decision::Move { to: TRASH.into() });
    // A review never overrides a flag or the person's own hands-off mark.
    let mut flagged = input(true);
    flagged.flagged = true;
    assert_eq!(
        decide(flagged),
        Decision::Stay {
            reason: StayReason::Flagged
        }
    );
    let mut hands_off = input(true);
    hands_off.hands_off = true;
    assert_eq!(decide(hands_off), Decision::HandsOff);
}

#[test]
fn unread_permission_is_specific_to_safe_destinations() {
    let mut policy = scope();
    policy.allow_trash = true;
    policy.folders.push(TRASH.into());
    policy.allow_unread_attachments_for_folders = vec![ARCHIVE.into(), TRASH.into()];
    for (folder, expected) in [
        (None, Decision::Move { to: ARCHIVE.into() }),
        (
            Some("Finance"),
            Decision::Stay {
                reason: StayReason::AttachmentUnread,
            },
        ),
        (
            Some(TRASH),
            Decision::Stay {
                reason: StayReason::AttachmentUnread,
            },
        ),
    ] {
        let body = verdict(Kind::Reference, folder, true);
        assert_eq!(
            decide(Input {
                auto_move: &policy,
                verdict: Some(&body),
                score: Score::Disabled,
                flagged: false,
                hands_off: false,
                seen: true,
                event_review: false
            }),
            expected
        );
    }
}
