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
        attachment_unread: unread,
    }
}
fn scope() -> AutoMove {
    AutoMove {
        folders: vec!["Finance".into()],
        classes: vec!["voucher".into()],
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
            stay(UnreadOptional),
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
fn new_safety_rules_and_precedence() {
    let config = scope();
    let body = verdict(Kind::Reference, Some("Finance"), true);
    let mut input = Input {
        flagged: false,
        hands_off: false,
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
            seen: false,
            verdict: Some(&body),
            score: Score::Disabled,
            auto_move: &expanded,
        }),
        Decision::Move { to: ARCHIVE.into() }
    );
}
