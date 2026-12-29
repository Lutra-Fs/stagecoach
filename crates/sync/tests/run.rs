use crate::common::*;
use stagecoach_types::*;

#[test]
fn service_outage_marks_nothing_and_only_the_service_variant_counts_as_an_outage() {
    // The same wording under the two variants: the wording never selects the policy.
    let message = "no classifier configured";
    for (failure, outage) in [
        (JudgeError::Service(message.into()), true),
        (JudgeError::Configuration(message.into()), false),
    ] {
        let f = Fixture::new(8);
        f.judge.failure.replace(Some(failure));
        let r = f.run(false);
        assert_eq!(f.judge.calls.borrow().len(), 1);
        assert_eq!(r.judged, 0);
        assert_eq!(r.unjudgeable, 0);
        assert_eq!(f.store.writes.get(), 0);
        assert_eq!(r.service_failure.as_deref(), Some(message));
        assert_eq!(
            r.classifier == stagecoach_sync::run::ClassifierObservation::Outage,
            outage
        );
        assert_eq!(r.exit_code(), 1);
        assert!(f.mail.moves.calls.borrow().is_empty());
        // A configuration fault alerts now; an outage is left to the run summary.
        assert_eq!(r.alerts.len(), usize::from(!outage));
        assert_eq!(f.notify.0.borrow().len(), usize::from(!outage));
    }
}

#[test]
fn poison_mail_waits_for_retry_with_a_backoff_that_doubles_and_caps_at_one_day() {
    let mut f = Fixture::new(4);
    f.judge.poison.borrow_mut().insert(envelope(1).key);
    let r = f.run(false);
    assert_eq!(
        (r.judged, r.unjudgeable, r.executed, r.exit_code()),
        (3, 1, 3, 0)
    );
    assert_eq!(
        f.store.verdict(&envelope(1).key).unwrap().unwrap().body,
        VerdictBody::Unjudgeable {
            error: "invalid twice".into(),
            fail_count: 1,
            retry_after: f.cfg.now + 1800
        }
    );
    f.judge.calls.borrow_mut().clear();
    f.cfg.now += 1799;
    assert_eq!(f.run(false).attempts, 0);
    assert!(f.judge.calls.borrow().is_empty());
    f.cfg.now += 1;
    assert_eq!(f.run(false).unjudgeable, 1);
    assert_eq!(f.judge.calls.borrow().as_slice(), &[envelope(1).key]);
    let mut f = Fixture::new(1);
    f.judge.poison.borrow_mut().insert(envelope(0).key);
    for count in 1..9 {
        assert_eq!(f.run(false).exit_code(), 1);
        let v = f.store.verdict(&envelope(0).key).unwrap().unwrap();
        if let VerdictBody::Unjudgeable {
            fail_count,
            retry_after,
            ..
        } = v.body
        {
            assert_eq!(fail_count, count);
            assert_eq!(
                retry_after - f.cfg.now,
                (1800 * (1_i64 << (count - 1))).min(86400)
            );
            f.cfg.now = retry_after;
        } else {
            panic!("expected failure");
        }
    }
}
#[test]
fn changed_policy_or_model_retries_failures_but_keeps_judged_mail_until_rejudge() {
    // Unjudgeable mail retries immediately on a policy or model change with backoff reset.
    for (field, expected) in [("policy", "p2"), ("model", "new-model")] {
        let body = VerdictBody::Unjudgeable {
            error: "old".into(),
            fail_count: 9,
            retry_after: i64::MAX,
        };
        let f = Fixture::new(1);
        f.store.put_verdict(&stored(0, body)).unwrap();
        if field == "policy" {
            *f.judge.policy.borrow_mut() = expected.into();
        } else {
            *f.judge.model.borrow_mut() = expected.into();
        }
        f.judge.poison.borrow_mut().insert(envelope(0).key);
        let r = f.run(false);
        let v = f.store.verdict(&envelope(0).key).unwrap().unwrap();
        let current = if field == "policy" {
            &v.policy
        } else {
            &v.model
        };
        assert_eq!(current, expected, "{field}");
        assert_eq!(r.attempts, 1, "{field}");
        assert_eq!(r.judged, 0, "{field}");
        assert!(
            matches!(v.body, VerdictBody::Unjudgeable { fail_count: 1, retry_after, .. } if retry_after == f.cfg.now + 1800),
            "{field}"
        );
    }

    // Already-judged mail stays judged across policy changes in normal sync, still
    // participates in move planning, and does not trigger an old-unjudged alert.
    let mut f = Fixture::new(2);
    f.store.put_verdict(&stored(0, good())).unwrap();
    f.store.put_verdict(&stored(1, good())).unwrap();
    f.store.set_hands_off(&envelope(1).key, 1).unwrap();
    f.cfg.now = 2_000_000_000;
    *f.judge.policy.borrow_mut() = "p2".into();
    let r = f.run(true);
    assert_eq!(r.judged, 0);
    assert_eq!(r.planned_moves, 1);
    assert!(r.alerts.is_empty());
    assert_eq!(
        f.store.verdict(&envelope(0).key).unwrap().unwrap().policy,
        "p1"
    );

    // Explicit --rejudge reclassifies unsettled mail under the new policy while
    // skipping hands-off mail.
    f.cfg.rejudge = true;
    let r = f.run(false);
    assert_eq!(r.judged, 1);
    assert_eq!(
        f.store.verdict(&envelope(0).key).unwrap().unwrap().policy,
        "p2"
    );
    assert_eq!(
        f.store.verdict(&envelope(1).key).unwrap().unwrap().policy,
        "p1"
    );
}
#[test]
fn dry_run_plans_without_writes_and_reports_failure_without_notification() {
    let f = Fixture::new(3);
    let r = f.run(true);
    assert_eq!(
        (r.seen, r.judged, r.planned_moves, r.executed),
        (3, 3, 3, 0)
    );
    assert_eq!(r.plan.len(), 3);
    assert!((0..3).all(|id| f.store.verdict(&envelope(id).key).unwrap().is_none()));
    assert_eq!(f.store.writes.get(), 0);
    assert!(f.mail.moves.calls.borrow().is_empty());
    assert!(f.notify.0.borrow().is_empty());
    assert_eq!(r.exit_code(), 0);
    let f = Fixture::new(1);
    f.judge
        .failure
        .replace(Some(JudgeError::Service("classifier down".into())));
    let r = f.run(true);
    assert_eq!(r.alerts.len(), 1);
    assert!(f.notify.0.borrow().is_empty());
    assert_eq!(f.store.writes.get(), 0);
}
#[test]
fn oldest_unjudged_alert_waits_for_the_threshold_and_ignores_mail_judged_this_run() {
    let f = Fixture::new(1);
    f.mail.update(0, |e| e.date = "1970-01-01T00:00:00Z".into());
    assert!(f.run(false).alerts.is_empty());
    let mut f = Fixture::new(1);
    f.mail.update(0, |e| e.date = "1970-01-01T00:00:00Z".into());
    f.cfg.now = 48 * 3600;
    f.cfg.batch_cap = 0;
    assert!(f.run(false).alerts.is_empty());
    // Past the threshold, genuinely unjudged mail alerts.
    f.cfg.now += 1;
    assert_eq!(f.run(false).alerts.len(), 1);
    // Unjudgeable mail parked in backoff does not alert every hour.
    f.store
        .put_verdict(&stored(
            0,
            VerdictBody::Unjudgeable {
                error: "bad".into(),
                fail_count: 1,
                retry_after: f.cfg.now + 86400,
            },
        ))
        .unwrap();
    assert!(f.run(false).alerts.is_empty());
    // Once its backoff expires without being retried/judged, it alerts again.
    f.cfg.now += 86400;
    assert_eq!(f.run(false).alerts.len(), 1);
}
#[test]
fn backend_store_and_protection_lookup_failures_are_loud_without_verdicts_or_moves() {
    // Every dependency and stage: a listing, reading, verdict lookup, write,
    // corrections or hands-off failure is one loud alert and nothing else.
    for fault in [
        "list",
        "read",
        "read_missing",
        "verdicts",
        "write",
        "corrections",
        "hands_off",
    ] {
        let f = Fixture::new(1);
        match fault {
            "list" => f.mail.list_failure.set(true),
            "read" => f.mail.read_service.set(true),
            "read_missing" => f.mail.read_missing.set(true),
            "verdicts" => f.store.fail.set(true),
            "write" => f.store.fail_write.set(true),
            "corrections" => f.store.fail_corrections.set(true),
            _ => f.store.fail_hands.set(true),
        }
        let r = f.run(false);
        assert_eq!(r.exit_code(), 1, "{fault}");
        assert_eq!(r.executed, 0, "{fault}");
        // Only the hands-off check at planning comes after the judgment was published.
        assert_eq!(
            f.store.writes.get(),
            usize::from(fault == "hands_off"),
            "{fault}"
        );
        assert!(f.mail.moves.calls.borrow().is_empty(), "{fault}");
        // A mail that vanished is an error, not an outage; every other failure alerts.
        assert_eq!(
            r.alerts.len(),
            usize::from(fault != "read_missing"),
            "{fault}"
        );
    }
}
#[test]
fn unread_flagged_and_hands_off_mail_stay_in_place() {
    let f = Fixture::new(1);
    f.mail.unread_attachment.set(true);
    let r = f.run(false);
    assert_eq!(r.judged, 1);
    assert_eq!(
        r.plan[0].decision,
        Decision::Stay {
            reason: StayReason::AttachmentUnread
        }
    );
    assert_eq!(r.executed, 0);
    let f = Fixture::new(2);
    f.mail.update(0, |e| e.flagged = true);
    f.store.set_hands_off(&envelope(1).key, f.cfg.now).unwrap();
    let r = f.run(false);
    assert_eq!(r.executed, 0);
    assert_eq!(
        r.plan
            .iter()
            .find(|p| p.key == envelope(0).key)
            .unwrap()
            .decision,
        Decision::Stay {
            reason: StayReason::Flagged
        }
    );
    assert_eq!(
        r.plan
            .iter()
            .find(|p| p.key == envelope(1).key)
            .unwrap()
            .decision,
        Decision::HandsOff
    );
}

#[test]
fn relocated_or_mismatched_mail_cannot_be_judged_scored_cached_or_moved() {
    // The census location went stale (the mail was moved or its id changed): one read
    // proves it, nothing is judged, scored or moved, and nothing is written.
    struct NeverScore;
    impl Scorer for NeverScore {
        fn score(&self, _: &Message) -> Score {
            panic!("mismatched mail reached scorer")
        }
    }
    for cached in [false, true] {
        for mismatched in [false, true] {
            let f = Fixture::new(1);
            if cached {
                f.store.put_verdict(&stored(0, good())).unwrap();
            }
            let writes_before = f.store.writes.get();
            f.mail.relocate.set(true);
            f.mail.wrong_identity.set(mismatched);
            let r = stagecoach_sync::run::sync(
                stagecoach_sync::run::Deps {
                    mail: &f.mail,
                    store: &f.store,
                    judge: &f.judge,
                    scorer: &NeverScore,
                    notify: &f.notify,
                    mover: stagecoach_journal::Mover::new(&f.mail, &f.store, ["Work"]),
                },
                &f.cfg,
                false,
            );
            assert_eq!(r.executed, 0);
            assert_eq!(r.exit_code(), 1);
            assert_eq!(f.mail.reads.borrow().len(), 1);
            assert_eq!(f.mail.reads.borrow()[0].id, "0");
            assert_eq!(f.store.writes.get(), writes_before);
            assert!(f.judge.calls.borrow().is_empty());
            assert!(f.mail.moves.calls.borrow().is_empty());
        }
    }
}

#[test]
fn disabled_scorer_keeps_the_class_scope_and_ignores_stored_scores() {
    for cached in [false, true] {
        for allowed in [false, true] {
            let mut f = Fixture::new(1);
            if cached {
                f.store.put_verdict(&stored(0, good())).unwrap();
            }
            if !allowed {
                f.cfg.auto_move.classes.clear();
            }
            f.scorer.0.set(Score::Disabled);
            f.cfg.scorer_enabled = false;
            let r = f.run(false);
            assert_eq!(r.executed, usize::from(allowed));
        }
    }
    let mut f = Fixture::new(1);
    f.cfg.batch_cap = 0;
    f.cfg.scorer_enabled = false;
    let mut verdict = stored(0, good());
    verdict.score = Some(0.9);
    f.store.put_verdict(&verdict).unwrap();
    let report = f.run(true);
    assert_eq!(
        (
            report.planned_moves,
            report.timings.read.count,
            report.timings.score.count
        ),
        (1, 0, 0)
    );
}

#[test]
fn cached_mail_without_a_usable_score_is_rescored_within_the_batch_and_cached_evidence_is_reused() {
    for score in [
        Score::Disabled,
        Score::Failing,
        Score::Ok(0.1),
        Score::Ok(0.9),
    ] {
        for unread in [false, true] {
            let mut f = Fixture::new(1);
            f.cfg.scorer_enabled = score != Score::Disabled;
            f.store.put_verdict(&stored(0, good())).unwrap();
            f.scorer.0.set(score);
            f.mail.unread_attachment.set(unread);
            let r = f.run(false);
            assert_eq!(
                r.executed,
                usize::from(
                    score == Score::Disabled || (!unread && matches!(score, Score::Ok(0.1)))
                )
            );
            if unread && score != Score::Disabled {
                assert_eq!(
                    r.plan[0].decision,
                    Decision::Stay {
                        reason: StayReason::AttachmentUnread
                    }
                );
            }
        }
    }
    // Cached evidence authorizes the move without fetching the body under lock.
    for unread in [false, true] {
        let mut f = Fixture::new(1);
        f.cfg.batch_cap = 0;
        f.scorer.0.set(Score::Failing);
        f.mail.unread_attachment.set(unread);
        let mut verdict = stored(0, good());
        verdict.score = Some(0.1);
        f.store.put_verdict(&verdict).unwrap();
        let preview = f.run(true);
        assert_eq!(
            (
                preview.planned_moves,
                preview.timings.read.count,
                preview.timings.score.count
            ),
            (1, 0, 0)
        );
        let actual = f.run(false);
        assert_eq!(
            (
                actual.executed,
                actual.timings.read.count,
                actual.timings.score.count
            ),
            (1, 0, 0)
        );
    }
}

#[test]
fn service_failure_after_a_successful_judgment_keeps_that_prefix_for_review_without_moving() {
    for dry in [false, true] {
        let f = Fixture::new(3);
        f.judge.service_after.set(Some(1));
        let r = f.run(dry);
        assert_eq!(r.judged, 1);
        assert_eq!(r.attempts, 2);
        assert_eq!(r.timings.judge.count, 2);
        assert_eq!(
            (0..3)
                .filter(|id| f.store.verdict(&envelope(*id).key).unwrap().is_some())
                .count(),
            usize::from(!dry)
        );
        assert_eq!(r.executed, 0);
        assert_eq!(r.exit_code(), 1);
        assert_eq!(r.alerts.len(), usize::from(dry));
        if dry {
            assert_eq!(r.plan.iter().filter(|p| p.verdict.is_some()).count(), 1);
            assert!(r.timings.total_ms >= r.timings.judge.total_ms);
        } else {
            assert_eq!(f.store.writes.get(), 1);
        }
    }
}

#[test]
fn planning_reads_only_mail_it_may_judge() {
    // A failed read is not retried within the run, and unjudged mail is never read.
    let mut f = Fixture::new(100);
    f.cfg.batch_cap = 2;
    f.mail.read_missing.set(true);
    let r = f.run(true);
    assert_eq!(f.mail.reads.borrow().len(), 2);
    assert_eq!(r.timings.read.count, 2);
    assert_eq!(r.timings.score.count, 0);
    assert_eq!(r.timings.judge.count, 0);
    // Cached out-of-scope mail needs neither body nor score.
    let mut f = Fixture::new(30);
    f.cfg.auto_move.classes.clear();
    for id in 0..30 {
        f.store.put_verdict(&stored(id, good())).unwrap();
    }
    let r = f.run(true);
    assert_eq!(r.judged, 0);
    assert!(f.mail.reads.borrow().is_empty());
    assert_eq!(r.timings.score.count, 0);
    assert!(r.plan.iter().all(|p| p.decision
        == Decision::Stay {
            reason: StayReason::Unsure
        }));
}

#[test]
fn failed_or_unverified_move_is_nonzero_and_alerted() {
    let f = Fixture::new(2);
    f.mail.moves.fail.set(true);
    let r = f.run(false);
    assert_eq!(
        (r.planned_moves, r.executed, r.failed, r.exit_code()),
        (2, 0, 2, 1)
    );
    assert_eq!(r.alerts.len(), 1);
}
#[test]
fn successful_moves_receive_durable_key_and_folders() {
    let f = Fixture::new(1);
    let mut v = good();
    if let VerdictBody::Judged { folder, .. } = &mut v {
        *folder = Some("Finance".into());
    }
    f.store.put_verdict(&stored(0, v)).unwrap();
    let mut f = f;
    f.cfg.auto_move.folders.push("Finance".into());
    assert_eq!(f.run(false).executed, 1);
    assert_eq!(
        f.mail.moves.calls.borrow().as_slice(),
        &[(envelope(0).key, INBOX.into(), "Finance".into())]
    );
}
#[test]
fn cached_verdicts_avoid_rejudging() {
    let f = Fixture::new(2);
    assert_eq!(f.run(false).judged, 2);
    assert_eq!(f.run(false).judged, 0);
    assert_eq!(f.judge.calls.borrow().len(), 2);
}
#[test]
fn ratio_alert_requires_four_attempts_and_strict_threshold() {
    for (total, bad, alerts) in [(3, 3, 0), (4, 2, 0), (4, 3, 1)] {
        let f = Fixture::new(total);
        f.judge
            .poison
            .borrow_mut()
            .extend((0..bad).map(|i| envelope(i).key));
        let r = f.run(false);
        assert_eq!(r.alerts.len(), alerts, "total={total}, bad={bad}");
    }
}
#[test]
fn enabled_scorer_failing_or_high_cannot_authorize_moves() {
    for score in [Score::Failing, Score::Ok(0.3), Score::Ok(0.7)] {
        let f = Fixture::new(1);
        f.scorer.0.set(score);
        assert_eq!(f.run(false).executed, 0);
    }
}
#[test]
fn corrections_are_requested_with_fixed_bound() {
    let f = Fixture::new(1);
    f.run(false);
    assert_eq!(f.store.correction_calls.borrow().as_slice(), &[20]);
}
#[test]
fn duplicate_keys_are_only_processed_once() {
    let f = Fixture::new(1);
    f.mail.duplicate_census.set(true);
    let r = f.run(false);
    assert_eq!((r.seen, r.judged, r.executed), (1, 1, 1));
}
#[test]
fn zero_cap_and_empty_inbox_are_successful() {
    let mut f = Fixture::new(1);
    f.cfg.batch_cap = 0;
    let r = f.run(false);
    assert_eq!((r.judged, r.executed, r.exit_code()), (0, 0, 0));
    assert_eq!(Fixture::new(0).run(false).exit_code(), 0);
}
#[test]
fn invalid_configuration_cannot_move() {
    let mut f = Fixture::new(1);
    f.cfg.auto_move.score_low = f32::NAN;
    assert_eq!(f.run(false).exit_code(), 1);
    assert!(f.mail.moves.calls.borrow().is_empty());
}
#[test]
fn clearing_census_flag_before_classification_does_not_skip_enabled_scorer() {
    use stagecoach_sync::run::{sync, Deps};
    use std::cell::Cell;
    struct CountingScorer {
        score: Score,
        calls: Cell<usize>,
    }
    impl Scorer for CountingScorer {
        fn score(&self, message: &Message) -> Score {
            assert!(!message.envelope.flagged);
            self.calls.set(self.calls.get() + 1);
            self.score
        }
    }
    for score in [Score::Failing, Score::Ok(0.9), Score::Disabled] {
        let mut f = Fixture::new(1);
        f.cfg.scorer_enabled = score != Score::Disabled;
        f.mail.update(0, |e| e.flagged = true);
        f.mail.unflag_after_list.set(true);
        let scorer = CountingScorer {
            score,
            calls: Cell::new(0),
        };
        let r = sync(
            Deps {
                mail: &f.mail,
                store: &f.store,
                judge: &f.judge,
                scorer: &scorer,
                notify: &f.notify,
                mover: stagecoach_journal::Mover::new(&f.mail, &f.store, ["Work"]),
            },
            &f.cfg,
            false,
        );
        assert_eq!(r.judged, 1);
        assert_eq!(scorer.calls.get(), usize::from(score != Score::Disabled));
        let expected_moves = usize::from(score == Score::Disabled);
        assert_eq!(r.planned_moves, expected_moves);
        assert_eq!(r.executed, expected_moves);
        assert_eq!(f.mail.moves.calls.borrow().len(), expected_moves);
        match score {
            Score::Failing => assert_eq!(
                r.plan[0].decision,
                Decision::Stay {
                    reason: StayReason::Unsure
                }
            ),
            Score::Ok(_) => assert_eq!(
                r.plan[0].decision,
                Decision::Stay {
                    reason: StayReason::MaybeTodo
                }
            ),
            Score::Disabled => {
                assert_eq!(r.plan[0].decision, Decision::Move { to: ARCHIVE.into() })
            }
        }
    }
}
#[test]
fn delayed_classification_cannot_overwrite_a_newer_verdict() {
    use stagecoach_sync::run::{sync, Deps};

    struct InterleavedJudge<'a> {
        store: &'a Mem,
        replacement: Verdict,
        mail_failure: bool,
    }
    impl Judge for InterleavedJudge<'_> {
        fn judge(&self, _: &Message, _: &[Correction]) -> Result<VerdictBody, JudgeError> {
            // Another run publishes after selection, before this result returns.
            let _guard = self.store.lock().unwrap();
            self.store.put_verdict(&self.replacement).unwrap();
            if self.mail_failure {
                Err(JudgeError::Mail("invalid twice".into()))
            } else {
                Ok(good())
            }
        }
        fn model(&self) -> String {
            "fake".into()
        }
        fn policy_hash(&self) -> String {
            "p1".into()
        }
    }

    for existing in [false, true] {
        for mail_failure in [false, true] {
            let f = Fixture::new(1);
            if existing {
                f.store
                    .put_verdict(&stored(
                        0,
                        VerdictBody::Unjudgeable {
                            error: "old".into(),
                            fail_count: 1,
                            retry_after: 0,
                        },
                    ))
                    .unwrap();
            }
            f.store.require_write_lock.set(true);
            let mut replacement = stored(0, good());
            if let VerdictBody::Judged { kind, .. } = &mut replacement.body {
                *kind = Kind::UserAction;
            }
            let judge = InterleavedJudge {
                store: &f.store,
                replacement: replacement.clone(),
                mail_failure,
            };
            let writes = f.store.writes.get();
            let r = sync(
                Deps {
                    mail: &f.mail,
                    store: &f.store,
                    judge: &judge,
                    scorer: &f.scorer,
                    notify: &f.notify,
                    mover: stagecoach_journal::Mover::new(&f.mail, &f.store, ["Work"]),
                },
                &f.cfg,
                false,
            );
            assert_eq!(r.exit_code(), 0);
            assert!(r.errors.is_empty());
            assert_eq!(
                f.store.verdict(&envelope(0).key).unwrap(),
                Some(replacement)
            );
            assert_eq!(f.store.writes.get(), writes + 1);
            assert!(matches!(
                r.plan[0].decision,
                Decision::Stay {
                    reason: StayReason::Todo
                }
            ));
            assert!(f.mail.moves.calls.borrow().is_empty());
            assert!(f.store.lock().is_ok(), "publication guard must be released");
        }
    }
}
#[test]
fn judged_messages_are_read_once_even_when_executed() {
    let f = Fixture::new(4);
    let r = f.run(false);
    assert_eq!(r.executed, 4);
    assert_eq!(f.mail.reads.borrow().len(), 4);
    assert_eq!(r.timings.read.count, 4);
    assert_eq!(r.timings.judge.count, 4);
    assert_eq!(r.timings.score.count, 4);
    assert_eq!(r.timings.act.count, 1);
}
#[test]
fn missing_scores_use_remaining_batch_slots_newest_first_and_persist() {
    let mut f = Fixture::new(8);
    f.cfg.batch_cap = 3;
    f.scorer.0.set(Score::Ok(0.9));
    for id in 0..7 {
        f.store.put_verdict(&stored(id, good())).unwrap();
    }
    let r = f.run(false);
    assert_eq!(
        (r.judged, r.timings.read.count, r.timings.score.count),
        (1, 3, 3)
    );
    assert_eq!(
        f.mail
            .reads
            .borrow()
            .iter()
            .map(|at| at.id.as_str())
            .collect::<Vec<_>>(),
        ["7", "6", "5"]
    );
    assert_eq!(
        f.store.verdict(&envelope(6).key).unwrap().unwrap().score,
        Some(0.9)
    );
    f.mail.reads.borrow_mut().clear();
    let r = f.run(false);
    assert_eq!(
        (r.judged, r.timings.read.count, r.timings.score.count),
        (0, 3, 3)
    );
    assert_eq!(
        f.mail
            .reads
            .borrow()
            .iter()
            .map(|at| at.id.as_str())
            .collect::<Vec<_>>(),
        ["4", "3", "2"]
    );
}
#[test]
fn judge_time_scores_are_reused_and_failed_scores_retry_only_with_budget() {
    let mut f = Fixture::new(2);
    f.cfg.batch_cap = 2;
    f.scorer.0.set(Score::Ok(0.9));
    let first = f.run(false);
    assert_eq!((first.judged, first.timings.score.count), (2, 2));
    f.scorer.0.set(Score::Failing);
    let second = f.run(false);
    assert_eq!(
        (
            second.judged,
            second.timings.read.count,
            second.timings.score.count
        ),
        (0, 0, 0)
    );
    assert!(second.plan.iter().all(|p| p.decision
        == Decision::Stay {
            reason: StayReason::MaybeTodo
        }));
    let mut missing = stored(0, good());
    missing.score = None;
    f.store.put_verdict(&missing).unwrap();
    let failed = f.run(false);
    assert_eq!((failed.judged, failed.timings.score.count), (0, 1));
    assert_eq!(
        f.store.verdict(&envelope(0).key).unwrap().unwrap().score,
        None
    );
    f.cfg.batch_cap = 0;
    let deferred = f.run(false);
    assert_eq!(
        (deferred.timings.read.count, deferred.timings.score.count),
        (0, 0)
    );
    assert_eq!(
        deferred
            .plan
            .iter()
            .find(|p| p.key == envelope(0).key)
            .unwrap()
            .decision,
        Decision::Stay {
            reason: StayReason::Unsure
        }
    );
    f.cfg.batch_cap = 1;
    f.scorer.0.set(Score::Ok(0.9));
    let retried = f.run(true);
    assert_eq!(retried.timings.score.count, 1);
    assert_eq!(
        f.store.verdict(&envelope(0).key).unwrap().unwrap().score,
        None
    );
}
#[test]
fn score_retry_budget_skips_hands_off_mail_even_across_failed_runs() {
    let mut f = Fixture::new(2);
    f.cfg.batch_cap = 1;
    for id in 0..2 {
        f.store.put_verdict(&stored(id, good())).unwrap();
    }
    f.store.set_hands_off(&envelope(1).key, f.cfg.now).unwrap();
    for score in [Score::Failing, Score::Failing, Score::Ok(0.1)] {
        f.scorer.0.set(score);
        let report = f.run(false);
        assert_eq!(report.judged, 0);
        assert_eq!(
            (report.timings.read.count, report.timings.score.count),
            (1, 1)
        );
        assert_eq!(
            report
                .plan
                .iter()
                .find(|p| p.key == envelope(1).key)
                .unwrap()
                .decision,
            Decision::HandsOff
        );
        assert_eq!(report.executed, usize::from(matches!(score, Score::Ok(_))));
        assert_eq!(
            f.store.verdict(&envelope(1).key).unwrap().unwrap().score,
            None
        );
    }
}
#[test]
fn score_retry_protection_lookup_failure_prevents_body_and_service_io() {
    let f = Fixture::new(1);
    f.store.put_verdict(&stored(0, good())).unwrap();
    f.store.fail_hands.set(true);
    let report = f.run(false);
    assert_eq!(report.exit_code(), 1);
    assert_eq!(
        (
            report.timings.read.count,
            report.timings.score.count,
            report.executed
        ),
        (0, 0, 0)
    );
    assert!(report
        .errors
        .iter()
        .any(|e| e.contains("hands-off lookup failed")));
}
#[test]
fn interrupted_judging_retains_truthful_decisions_and_move_counts() {
    for dry_run in [false, true] {
        for protection in 0..3 {
            let f = Fixture::new(3);
            // Newest mail is selected first; the following judgment fails.
            if protection == 1 {
                f.mail.update(2, |e| e.flagged = true);
            } else if protection == 2 {
                f.store.set_hands_off(&envelope(2).key, f.cfg.now).unwrap();
            }
            f.judge.service_after.set(Some(1));
            let report = f.run(dry_run);
            assert!(report.service_failure.is_some());
            assert_eq!(report.exit_code(), 1);
            assert_eq!((report.judged, report.plan.len()), (1, 1));
            let row = &report.plan[0];
            assert_eq!(row.key, envelope(2).key);
            assert_eq!(row.verdict, Some(good()));
            assert_eq!(row.score, Some(Score::Ok(0.1)));
            assert_eq!(
                row.decision,
                match protection {
                    0 => Decision::Move { to: ARCHIVE.into() },
                    1 => Decision::Stay {
                        reason: StayReason::Flagged
                    },
                    _ => Decision::HandsOff,
                }
            );
            assert_eq!(report.planned_moves, usize::from(protection == 0));
            assert_eq!(report.executed, 0);
            assert!(f.mail.moves.calls.borrow().is_empty());
            assert_eq!(
                f.store.verdict(&envelope(2).key).unwrap().is_some(),
                !dry_run
            );
        }
    }
}
#[test]
fn automatic_moves_revalidate_protections_under_mover_lock() {
    use stagecoach_sync::run::{sync, Deps};
    use std::cell::Cell;
    for change in 0..7 {
        let f = Fixture::new(1);
        let mut v = stored(0, good());
        if let VerdictBody::Judged { kind, .. } = &mut v.body {
            *kind = Kind::OptionalReading;
        }
        v.score = Some(0.1);
        f.store.put_verdict(&v).unwrap();
        let changed = Cell::new(false);
        let hook = || {
            let key = &envelope(0).key;
            assert!(f.store.write_lock.load(std::sync::atomic::Ordering::SeqCst));
            if changed.replace(true) {
                return;
            }
            match change {
                0 => f.store.set_hands_off(key, f.cfg.now).unwrap(),
                1 => f.mail.update(0, |e| e.seen = false),
                2 => f.mail.update(0, |e| e.flagged = true),
                3 => f.mail.update(0, |e| e.key = MailKey("replacement".into())),
                4 => f.store.fail_hands.set(true),
                5 => {
                    let mut v = stored(0, good());
                    if let VerdictBody::Judged { kind, .. } = &mut v.body {
                        *kind = Kind::UserAction;
                    }
                    f.store.put_verdict(&v).unwrap();
                }
                _ => (),
            }
        };
        let mail = ScriptMail {
            mail: &f.mail,
            before_list: &hook,
            before_move: &|| {},
        };
        let mover = stagecoach_journal::Mover::new(&mail, &f.store, ["Work"]);
        let r = sync(
            Deps {
                mail: &f.mail,
                store: &f.store,
                judge: &f.judge,
                scorer: &f.scorer,
                notify: &f.notify,
                mover,
            },
            &f.cfg,
            false,
        );
        assert_eq!(r.planned_moves, 1);
        assert_eq!(
            r.executed,
            usize::from(change == 6),
            "change {change}: {:?}",
            r.errors
        );
        assert_eq!(r.failed, usize::from(change != 6));
        assert!(!f.store.write_lock.load(std::sync::atomic::Ordering::SeqCst));
    }
}
#[test]
fn move_service_failure_stops_remaining_moves_and_keeps_verdicts() {
    let f = Fixture::new(3);
    f.mail
        .inner
        .script(stagecoach_journal::testing::MoveFault::Noop);
    f.mail
        .inner
        .script(stagecoach_journal::testing::MoveFault::ServiceAfter);
    let r = f.run(false);
    assert!(r.service_failure.is_some());
    assert_eq!(r.judged, 3);
    assert_eq!(f.store.writes.get(), 3);
    assert_eq!(f.mail.moves.calls.borrow().len(), 2);
    assert_eq!(f.store.open_intents().unwrap().len(), 3);
    assert_eq!(r.exit_code(), 1);
}
#[test]
fn competing_judgment_cannot_publish_during_authorized_move() {
    use stagecoach_sync::run::{sync, Deps};
    let mut f = Fixture::new(1);
    f.cfg.rejudge = true;
    f.store.require_write_lock.set(true);
    let hook = || {
        let before = f.store.verdict(&envelope(0).key).unwrap();
        let writes = f.store.writes.get();
        *f.judge.policy.borrow_mut() = "competing-policy".into();
        let competing = f.run(false);
        assert_eq!(competing.exit_code(), 1);
        assert!(competing.errors[0].contains("shared write lock busy"));
        assert_eq!(f.store.writes.get(), writes);
        assert_eq!(f.store.verdict(&envelope(0).key).unwrap(), before);
    };
    let mail = ScriptMail {
        mail: &f.mail,
        before_list: &|| {},
        before_move: &hook,
    };
    let mover = stagecoach_journal::Mover::new(&mail, &f.store, ["Work"]);
    let r = sync(
        Deps {
            mail: &f.mail,
            store: &f.store,
            judge: &f.judge,
            scorer: &f.scorer,
            notify: &f.notify,
            mover,
        },
        &f.cfg,
        false,
    );
    assert_eq!((r.executed, r.exit_code()), (1, 0));
    assert!(f.store.lock().is_ok());
}
#[test]
fn permanent_rejections_do_not_starve_later_moves_across_runs() {
    let f = Fixture::new(23);
    let order = f.mail.inner.list(INBOX, usize::MAX).unwrap();
    for envelope in &order[..20] {
        let mut duplicate = f.mail.inner.read(&envelope.at).unwrap();
        duplicate.envelope.at.folder = ARCHIVE.into();
        f.mail.inner.insert(duplicate);
    }
    // Leave one new eligible tail message for each of three runs.
    for envelope in &order[21..] {
        let mut message = f.mail.inner.read(&envelope.at).unwrap();
        message.envelope.flagged = true;
        f.mail.inner.insert(message);
    }
    for envelope in &order[20..23] {
        let mut message = f.mail.inner.read(&envelope.at).unwrap();
        message.envelope.flagged = false;
        f.mail.inner.insert(message);
        let report = f.run(false);
        assert_eq!(
            (report.executed, report.failed, report.deferred_moves),
            (1, 20, 0)
        );
        assert!(f.mail.inner.find(INBOX, &envelope.key).unwrap().is_none());
        assert!(f.mail.inner.find(ARCHIVE, &envelope.key).unwrap().is_some());
    }
}
#[test]
fn later_wave_outage_keeps_only_the_ordered_published_prefix_and_matter_inputs() {
    let mut f = Fixture::new(35);
    f.cfg.batch_cap = 35;
    f.cfg.matters_enabled = true;
    f.judge.service_after.set(Some(19));
    let report = f.run(false);
    let calls = f.judge.calls.borrow();
    assert_eq!((report.judged, report.attempts, calls.len()), (19, 20, 20));
    assert!(report.service_failure.is_some());
    assert_eq!(report.executed, 0);
    assert_eq!(f.store.correction_calls.borrow().len(), 2);
    let published: Vec<_> = f
        .store
        .matter_inputs()
        .unwrap()
        .into_iter()
        .map(|(m, v)| {
            assert_eq!(m.envelope.key, v.key);
            assert_eq!(f.store.verdict(&v.key).unwrap().unwrap(), v);
            v.key
        })
        .collect();
    assert_eq!(published, calls[..19]);
    assert_eq!(f.mail.reads.borrow().len(), 32);
}
fn unreadable() -> BackendError {
    BackendError::Unreadable("cannot read this message".into())
}
#[test]
fn unreadable_mail_is_unjudgeable_with_the_classifier_backoff_and_no_run_error() {
    let mut f = Fixture::new(4);
    f.mail
        .read_errors
        .borrow_mut()
        .insert("1".into(), unreadable);
    let r = f.run(false);
    assert_eq!(
        (
            r.judged,
            r.unjudgeable,
            r.attempts,
            r.executed,
            r.exit_code()
        ),
        (3, 1, 4, 3, 0)
    );
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert!(!f.judge.calls.borrow().contains(&envelope(1).key));
    let v = f.store.verdict(&envelope(1).key).unwrap().unwrap();
    assert_eq!((v.policy.as_str(), v.model.as_str()), ("p1", "fake"));
    assert_eq!(
        v.body,
        VerdictBody::Unjudgeable {
            error: "cannot read this message".into(),
            fail_count: 1,
            retry_after: f.cfg.now + 86400
        }
    );
    // Reported as this run's unjudgeable verdict, and `status` lists it as unjudgeable.
    let line = r.plan.iter().find(|p| p.key == envelope(1).key).unwrap();
    assert_eq!(line.verdict.as_ref(), Some(&v.body));
    assert!(!matches!(line.decision, Decision::Move { .. }));
    assert_eq!(
        f.store
            .unjudgeable()
            .unwrap()
            .into_iter()
            .map(|v| v.key)
            .collect::<Vec<_>>(),
        [envelope(1).key]
    );
    // Before its retry time the mail is not read again; quiet runs succeed.
    f.mail.reads.borrow_mut().clear();
    f.cfg.now += 86399;
    let r = f.run(false);
    assert_eq!((r.attempts, r.exit_code()), (0, 0));
    assert!(r.errors.is_empty() && f.mail.reads.borrow().is_empty());
    assert!(r.plan.iter().all(|p| p.verdict.is_none()));
    // At its retry time it is read once more and backs off twice as long. Like any mail
    // that failed while nothing was judged, that one run reports failure.
    f.cfg.now += 1;
    let r = f.run(false);
    assert_eq!((r.attempts, r.unjudgeable, r.judged), (1, 1, 0));
    assert!(r.errors.is_empty());
    assert_eq!(r.exit_code(), 1);
    assert!(matches!(
        f.store.verdict(&envelope(1).key).unwrap().unwrap().body,
        VerdictBody::Unjudgeable { fail_count: 2, retry_after, .. } if retry_after == f.cfg.now + 2 * 86400
    ));
    // A dry run reports it the same way and writes nothing.
    let f = Fixture::new(1);
    f.mail
        .read_errors
        .borrow_mut()
        .insert("0".into(), unreadable);
    let r = f.run(true);
    assert_eq!((r.unjudgeable, r.attempts), (1, 1));
    assert!(r.errors.is_empty());
    assert_eq!(f.store.writes.get(), 0);
    assert!(f.store.verdict(&envelope(0).key).unwrap().is_none());
}
#[test]
fn missing_or_refused_reads_and_unreadable_score_retries_record_no_unjudgeable_verdict() {
    let missing = || BackendError::NotFound("gone".into());
    let refused = || BackendError::Other("refused".into());
    for error in [missing as fn() -> BackendError, refused] {
        let f = Fixture::new(1);
        f.mail.read_errors.borrow_mut().insert("0".into(), error);
        let r = f.run(false);
        assert_eq!((r.unjudgeable, r.errors.len(), r.exit_code()), (0, 1, 1));
        assert!(f.store.verdict(&envelope(0).key).unwrap().is_none());
        assert!(f.store.unjudgeable().unwrap().is_empty());
    }
    // A judged mail awaiting only its score keeps its verdict and stays loud.
    let f = Fixture::new(1);
    f.store.put_verdict(&stored(0, good())).unwrap();
    f.mail
        .read_errors
        .borrow_mut()
        .insert("0".into(), unreadable);
    let r = f.run(false);
    assert_eq!((r.unjudgeable, r.errors.len(), r.exit_code()), (0, 1, 1));
    assert_eq!(
        f.store.verdict(&envelope(0).key).unwrap().unwrap().body,
        good()
    );
}
#[test]
fn score_batch_receives_only_uncalibrated_judged_messages_and_retries() {
    use stagecoach_sync::run::{sync, Deps};
    use std::cell::RefCell;

    struct MixedJudge;
    impl Judge for MixedJudge {
        fn judge(
            &self,
            mail: &Message,
            _: &[Correction],
        ) -> std::result::Result<VerdictBody, JudgeError> {
            self.judge_with_score(mail, &[]).map(|(body, _)| body)
        }
        fn judge_with_score(
            &self,
            mail: &Message,
            _: &[Correction],
        ) -> std::result::Result<(VerdictBody, Option<f32>), JudgeError> {
            if mail.envelope.key == envelope(1).key {
                Ok((good(), Some(0.25)))
            } else if mail.envelope.key == envelope(3).key {
                Err(JudgeError::Mail("unjudgeable".into()))
            } else {
                Ok((good(), None))
            }
        }
        fn model(&self) -> String {
            "fake".into()
        }
        fn policy_hash(&self) -> String {
            "p1".into()
        }
    }

    struct BatchScorer {
        batches: RefCell<Vec<Vec<MailKey>>>,
    }
    impl Scorer for BatchScorer {
        fn score(&self, _: &Message) -> Score {
            panic!("sync wave must call score_batch")
        }
        fn score_batch(&self, items: &[&Message]) -> Vec<Score> {
            self.batches
                .borrow_mut()
                .push(items.iter().map(|m| m.envelope.key.clone()).collect());
            items
                .iter()
                .map(|m| {
                    if m.envelope.key == envelope(0).key {
                        Score::Ok(0.05)
                    } else if m.envelope.key == envelope(2).key {
                        Score::Ok(0.15)
                    } else if m.envelope.key == envelope(4).key {
                        Score::Ok(0.35)
                    } else {
                        panic!("unexpected message in score_batch: {:?}", m.envelope.key)
                    }
                })
                .collect()
        }
    }

    let f = Fixture::new(5);
    // Message 0 is a score-only retry (judged, score: None).
    f.store.put_verdict(&stored(0, good())).unwrap();
    let scorer = BatchScorer {
        batches: RefCell::new(Vec::new()),
    };
    let r = sync(
        Deps {
            mail: &f.mail,
            store: &f.store,
            judge: &MixedJudge,
            scorer: &scorer,
            notify: &f.notify,
            mover: stagecoach_journal::Mover::new(
                &f.mail,
                &f.store,
                f.cfg.auto_move.folders.iter().cloned(),
            ),
        },
        &f.cfg,
        false,
    );
    let batches = scorer.batches.borrow();
    assert_eq!(batches.len(), 1);
    assert_eq!(
        batches[0],
        vec![envelope(4).key, envelope(2).key, envelope(0).key]
    );
    assert_eq!(r.timings.score.count, 4);
    assert_eq!(
        f.store.verdict(&envelope(0).key).unwrap().unwrap().score,
        Some(0.05)
    );
    assert_eq!(
        f.store.verdict(&envelope(1).key).unwrap().unwrap().score,
        Some(0.25)
    );
    assert_eq!(
        f.store.verdict(&envelope(2).key).unwrap().unwrap().score,
        Some(0.15)
    );
    assert_eq!(
        f.store.verdict(&envelope(3).key).unwrap().unwrap().score,
        None
    );
    assert_eq!(
        f.store.verdict(&envelope(4).key).unwrap().unwrap().score,
        Some(0.35)
    );
}
#[test]
fn score_batch_stops_at_fatal_read_or_judge_error_mid_wave() {
    use stagecoach_sync::run::{sync, Deps};
    use std::cell::RefCell;

    struct RecordingScorer {
        batches: RefCell<Vec<Vec<MailKey>>>,
    }
    impl Scorer for RecordingScorer {
        fn score(&self, _: &Message) -> Score {
            panic!("sync wave must call score_batch")
        }
        fn score_batch(&self, items: &[&Message]) -> Vec<Score> {
            self.batches
                .borrow_mut()
                .push(items.iter().map(|m| m.envelope.key.clone()).collect());
            vec![Score::Ok(0.1); items.len()]
        }
    }

    // Fatal BackendError::Service mid-wave (wave order is newest-first: 3, 2, 1, 0).
    let f = Fixture::new(4);
    f.mail
        .read_errors
        .borrow_mut()
        .insert("1".into(), || BackendError::Service("imap down".into()));
    let scorer = RecordingScorer {
        batches: RefCell::new(Vec::new()),
    };
    let r = sync(
        Deps {
            mail: &f.mail,
            store: &f.store,
            judge: &f.judge,
            scorer: &scorer,
            notify: &f.notify,
            mover: stagecoach_journal::Mover::new(
                &f.mail,
                &f.store,
                f.cfg.auto_move.folders.iter().cloned(),
            ),
        },
        &f.cfg,
        false,
    );
    assert_eq!(r.exit_code(), 1);
    assert_eq!(
        scorer.batches.borrow().as_slice(),
        &[vec![envelope(3).key, envelope(2).key]]
    );
    assert!(f.store.verdict(&envelope(3).key).unwrap().is_some());
    assert!(f.store.verdict(&envelope(2).key).unwrap().is_some());
    assert!(f.store.verdict(&envelope(1).key).unwrap().is_none());
    assert!(f.store.verdict(&envelope(0).key).unwrap().is_none());

    // Fatal JudgeError::Service mid-wave stops before remaining messages.
    let f = Fixture::new(4);
    f.judge.service_after.set(Some(2));
    let scorer = RecordingScorer {
        batches: RefCell::new(Vec::new()),
    };
    let r = sync(
        Deps {
            mail: &f.mail,
            store: &f.store,
            judge: &f.judge,
            scorer: &scorer,
            notify: &f.notify,
            mover: stagecoach_journal::Mover::new(
                &f.mail,
                &f.store,
                f.cfg.auto_move.folders.iter().cloned(),
            ),
        },
        &f.cfg,
        false,
    );
    assert_eq!(r.exit_code(), 1);
    assert_eq!(
        scorer.batches.borrow().as_slice(),
        &[vec![envelope(3).key, envelope(2).key]]
    );
    assert!(f.store.verdict(&envelope(1).key).unwrap().is_none());
    assert!(f.store.verdict(&envelope(0).key).unwrap().is_none());

    // Fatal JudgeError::Configuration mid-wave stops before remaining messages.
    struct ConfigFailOnSecond;
    impl Judge for ConfigFailOnSecond {
        fn judge(
            &self,
            mail: &Message,
            _: &[Correction],
        ) -> std::result::Result<VerdictBody, JudgeError> {
            if mail.envelope.key == envelope(1).key {
                Err(JudgeError::Configuration("bad key".into()))
            } else {
                Ok(good())
            }
        }
        fn model(&self) -> String {
            "fake".into()
        }
        fn policy_hash(&self) -> String {
            "p1".into()
        }
    }
    let f = Fixture::new(3);
    let scorer = RecordingScorer {
        batches: RefCell::new(Vec::new()),
    };
    let r = sync(
        Deps {
            mail: &f.mail,
            store: &f.store,
            judge: &ConfigFailOnSecond,
            scorer: &scorer,
            notify: &f.notify,
            mover: stagecoach_journal::Mover::new(
                &f.mail,
                &f.store,
                f.cfg.auto_move.folders.iter().cloned(),
            ),
        },
        &f.cfg,
        false,
    );
    assert_eq!(r.exit_code(), 1);
    assert_eq!(scorer.batches.borrow().as_slice(), &[vec![envelope(2).key]]);
    assert!(f.store.verdict(&envelope(2).key).unwrap().is_some());
    assert!(f.store.verdict(&envelope(1).key).unwrap().is_none());
    assert!(f.store.verdict(&envelope(0).key).unwrap().is_none());
}
#[test]
fn incomplete_score_batch_errors_and_failing_scores_alert_once() {
    use stagecoach_sync::run::{sync, Deps};

    struct ShortBatchScorer;
    impl Scorer for ShortBatchScorer {
        fn score(&self, _: &Message) -> Score {
            Score::Ok(0.1)
        }
        fn score_batch(&self, _: &[&Message]) -> Vec<Score> {
            vec![Score::Ok(0.1)]
        }
    }
    let f = Fixture::new(2);
    let r = sync(
        Deps {
            mail: &f.mail,
            store: &f.store,
            judge: &f.judge,
            scorer: &ShortBatchScorer,
            notify: &f.notify,
            mover: stagecoach_journal::Mover::new(
                &f.mail,
                &f.store,
                f.cfg.auto_move.folders.iter().cloned(),
            ),
        },
        &f.cfg,
        false,
    );
    assert_eq!(r.exit_code(), 1);
    assert!(
        r.errors
            .iter()
            .any(|e| e.contains("incomplete score batch")),
        "expected incomplete score batch error, got {:?}",
        r.errors
    );
    assert!(f.store.verdict(&envelope(0).key).unwrap().is_none());
    assert!(f.store.verdict(&envelope(1).key).unwrap().is_none());

    struct FailingBatchScorer;
    impl Scorer for FailingBatchScorer {
        fn score(&self, _: &Message) -> Score {
            Score::Failing
        }
        fn score_batch(&self, _: &[&Message]) -> Vec<Score> {
            vec![Score::Failing, Score::Ok(f32::NAN)]
        }
    }
    let f = Fixture::new(2);
    let r = sync(
        Deps {
            mail: &f.mail,
            store: &f.store,
            judge: &f.judge,
            scorer: &FailingBatchScorer,
            notify: &f.notify,
            mover: stagecoach_journal::Mover::new(
                &f.mail,
                &f.store,
                f.cfg.auto_move.folders.iter().cloned(),
            ),
        },
        &f.cfg,
        false,
    );
    assert_eq!(r.timings.score.count, 2);
    assert_eq!(
        r.alerts
            .iter()
            .filter(|(title, _)| title == "Scorer unavailable")
            .count(),
        1
    );
    assert_eq!(
        f.store.verdict(&envelope(0).key).unwrap().unwrap().score,
        None
    );
    assert_eq!(
        f.store.verdict(&envelope(1).key).unwrap().unwrap().score,
        None
    );
}

fn wal_commit_count(db_path: &std::path::Path) -> usize {
    let mut wal_os = db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let Ok(bytes) = std::fs::read(wal_os) else {
        return 0;
    };
    if bytes.len() < 32 {
        return 0;
    }
    let page_size = u32::from_be_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if page_size == 0 {
        return 0;
    }
    let header_salt = &bytes[16..24];
    let frame_size = 24 + page_size;
    let mut commits = 0;
    let mut offset = 32;
    while offset + frame_size <= bytes.len() {
        if &bytes[offset + 8..offset + 16] != header_salt {
            break;
        }
        let db_size = u32::from_be_bytes(bytes[offset + 4..offset + 8].try_into().unwrap());
        if db_size != 0 {
            commits += 1;
        }
        offset += frame_size;
    }
    commits
}

#[test]
fn sync_wave_persistence_uses_one_sqlite_commit_and_adopts_mid_wave_conflict() {
    use stagecoach_store::{event_reviews, SqliteStore};
    use stagecoach_sync::run::{sync, Deps};

    let review_verdict = || VerdictBody::Judged {
        kind: Kind::UserAction,
        folder: None,
        content_class: "meeting".into(),
        suggest_delete: false,
        next_step: "Confirm appointment".into(),
        deadline: None,
        attachment_unread: false,
        events: vec![MailEventCandidate {
            title: "Dentist".into(),
            start: "2026-12-01".into(),
            end: None,
            location: None,
            confirmed: false,
            has_attendees: false,
            change_kind: EventChangeKind::Create,
        }],
    };

    struct FixedJudge(VerdictBody);
    impl Judge for FixedJudge {
        fn policy_hash(&self) -> String {
            "p".into()
        }
        fn model(&self) -> String {
            "m".into()
        }
        fn judge(&self, _: &Message, _: &[Correction]) -> Result<VerdictBody, JudgeError> {
            Ok(self.0.clone())
        }
    }

    // 1. Constant 1 SQLite commit per wave regardless of wave size K (2 vs 16).
    for k in [2usize, 16usize] {
        let dir = std::env::temp_dir().join(format!(
            "stagecoach-sync-wave-{k}-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.db");
        let store = SqliteStore::open(&path).unwrap();

        let mut f = Fixture::new(k);
        f.cfg.batch_cap = k;
        f.cfg.events_enabled = true;
        f.cfg.matters_enabled = true;
        f.cfg.auto_move.classes.clear();
        let judge = FixedJudge(review_verdict());

        let before = wal_commit_count(&path);
        let r = sync(
            Deps {
                mail: &f.mail,
                store: &store,
                judge: &judge,
                scorer: &f.scorer,
                notify: &f.notify,
                mover: stagecoach_journal::Mover::new(&f.mail, &store, ["Work"]),
            },
            &f.cfg,
            false,
        );
        let commits = wal_commit_count(&path) - before;
        assert_eq!(r.exit_code(), 0, "errors: {:?}", r.errors);
        assert_eq!(r.judged, k);
        assert_eq!(commits, 1, "expected 1 SQLite commit for K={k}");
        assert_eq!(store.matter_inputs().unwrap().len(), k);
        assert_eq!(event_reviews(&store).unwrap().len(), k);

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 2. Concurrent verdict change mid-wave adopts the winner without overwriting it,
    // while publishing the remaining non-conflicting items in one SQLite commit.
    struct MidWaveConflictJudge<'a> {
        store: &'a SqliteStore,
        conflict_key: MailKey,
        body: VerdictBody,
    }
    impl Judge for MidWaveConflictJudge<'_> {
        fn policy_hash(&self) -> String {
            "p".into()
        }
        fn model(&self) -> String {
            "m".into()
        }
        fn judge(&self, message: &Message, _: &[Correction]) -> Result<VerdictBody, JudgeError> {
            if message.envelope.key == self.conflict_key {
                self.store
                    .put_verdict(&Verdict {
                        key: self.conflict_key.clone(),
                        body: good(),
                        score: None,
                        model: "other".into(),
                        policy: "p".into(),
                        at: 999,
                    })
                    .unwrap();
            }
            Ok(self.body.clone())
        }
    }

    let dir = std::env::temp_dir().join(format!(
        "stagecoach-sync-conflict-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("state.db");
    let store = SqliteStore::open(&path).unwrap();

    let mut f = Fixture::new(3);
    f.cfg.batch_cap = 3;
    f.cfg.events_enabled = true;
    f.cfg.matters_enabled = true;
    f.cfg.auto_move.classes.clear();
    let conflict_key = envelope(1).key;
    let judge = MidWaveConflictJudge {
        store: &store,
        conflict_key: conflict_key.clone(),
        body: review_verdict(),
    };
    let before = wal_commit_count(&path);
    let r = sync(
        Deps {
            mail: &f.mail,
            store: &store,
            judge: &judge,
            scorer: &f.scorer,
            notify: &f.notify,
            mover: stagecoach_journal::Mover::new(&f.mail, &store, ["Work"]),
        },
        &f.cfg,
        false,
    );
    let commits = wal_commit_count(&path) - before;
    assert_eq!(r.exit_code(), 0, "errors: {:?}", r.errors);
    assert!(r.errors.is_empty());
    // 1 commit for the competing put_verdict + 1 commit for the wave's remaining items.
    assert_eq!(commits, 2);
    // Competing winner is preserved; non-conflicting items (envelopes 0 and 2) are published.
    assert_eq!(
        store.verdict(&conflict_key).unwrap().unwrap().model,
        "other"
    );
    assert_eq!(store.verdict(&envelope(0).key).unwrap().unwrap().model, "m");
    assert_eq!(store.verdict(&envelope(2).key).unwrap().unwrap().model, "m");
    assert_eq!(store.matter_inputs().unwrap().len(), 2);
    assert_eq!(event_reviews(&store).unwrap().len(), 2);

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn inbox_wide_sync_uses_batched_verdicts_and_hands_off_lookups() {
    let reset_counts = |store: &Mem| {
        store.verdict_calls.set(0);
        store.verdicts_calls.set(0);
        store.is_hands_off_calls.set(0);
        store.hands_off_keys_calls.set(0);
    };

    // 1. Standard dry-run planning across already-judged inbox: 1 verdicts + 1 hands_off_keys, 0 single-key lookups.
    {
        let f = Fixture::new(12);
        for i in 0..12 {
            let mut v = stored(i, good());
            v.score = Some(0.1);
            f.store.put_verdict(&v).unwrap();
            if i % 3 == 0 {
                f.store.set_hands_off(&envelope(i).key, f.cfg.now).unwrap();
            }
        }
        reset_counts(&f.store);
        let r = f.run(true);
        assert_eq!(r.exit_code(), 0);
        assert_eq!(f.store.verdicts_calls.get(), 1);
        assert_eq!(f.store.hands_off_keys_calls.get(), 1);
        assert_eq!(f.store.verdict_calls.get(), 0);
        assert_eq!(f.store.is_hands_off_calls.get(), 0);
    }

    // 2. Rejudge + score-retry filtering reuse the single batched hands_off_keys lookup through planning.
    {
        let mut f = Fixture::new(10);
        f.cfg.rejudge = true;
        f.cfg.batch_cap = 0;
        for i in 0..10 {
            let mut v = stored(i, good());
            v.score = if i % 2 == 0 { None } else { Some(0.2) };
            f.store.put_verdict(&v).unwrap();
            if i % 4 == 0 {
                f.store.set_hands_off(&envelope(i).key, f.cfg.now).unwrap();
            }
        }
        reset_counts(&f.store);
        let r = f.run(true);
        assert_eq!(r.exit_code(), 0);
        assert_eq!(f.store.verdicts_calls.get(), 1);
        assert_eq!(f.store.hands_off_keys_calls.get(), 1);
        assert_eq!(f.store.verdict_calls.get(), 0);
        assert_eq!(f.store.is_hands_off_calls.get(), 0);
    }

    // 3. Score-retry filtering (without rejudge) loads hands_off_keys once and reuses it in planning.
    {
        let mut f = Fixture::new(10);
        f.cfg.scorer_enabled = true;
        f.cfg.batch_cap = 2;
        for i in 0..10 {
            let mut v = stored(i, good());
            v.score = None;
            f.store.put_verdict(&v).unwrap();
            // Mark all hands-off so none are eligible to move or retry-read, keeping picked empty.
            f.store.set_hands_off(&envelope(i).key, f.cfg.now).unwrap();
        }
        reset_counts(&f.store);
        let r = f.run(true);
        assert_eq!(r.exit_code(), 0);
        assert_eq!(f.store.verdicts_calls.get(), 1);
        assert_eq!(f.store.hands_off_keys_calls.get(), 1);
        assert_eq!(f.store.verdict_calls.get(), 0);
        assert_eq!(f.store.is_hands_off_calls.get(), 0);
    }
}

#[test]
#[ignore = "manual 2k-inbox sync planning micro-benchmark"]
fn benchmark_sync_planning_2k_inbox() {
    use std::time::Instant;

    let n = 2_000usize;
    let f = Fixture::new(n);
    for i in 0..n {
        let mut v = stored(i, good());
        v.score = Some(0.1);
        f.store.put_verdict(&v).unwrap();
        if i % 4 == 0 {
            f.store.set_hands_off(&envelope(i).key, f.cfg.now).unwrap();
        }
    }

    let iters = 5usize;
    let mut baseline_us = Vec::with_capacity(iters);
    let mut baseline_plan = None;
    let mut baseline_single_queries = 0usize;
    f.store.force_single_key_batch_fallback.set(true);
    for _ in 0..iters {
        f.store.verdict_calls.set(0);
        f.store.is_hands_off_calls.set(0);
        let t = Instant::now();
        let report = f.run(true);
        baseline_us.push(t.elapsed().as_micros());
        baseline_single_queries = f.store.verdict_calls.get() + f.store.is_hands_off_calls.get();
        baseline_plan = Some(report.plan);
    }
    baseline_us.sort_unstable();

    let mut batched_us = Vec::with_capacity(iters);
    let mut batched_plan = None;
    let mut batched_calls = (0usize, 0usize, 0usize, 0usize);
    f.store.force_single_key_batch_fallback.set(false);
    for _ in 0..iters {
        f.store.verdict_calls.set(0);
        f.store.verdicts_calls.set(0);
        f.store.is_hands_off_calls.set(0);
        f.store.hands_off_keys_calls.set(0);
        let t = Instant::now();
        let report = f.run(true);
        batched_us.push(t.elapsed().as_micros());
        batched_calls = (
            f.store.verdicts_calls.get(),
            f.store.hands_off_keys_calls.get(),
            f.store.verdict_calls.get(),
            f.store.is_hands_off_calls.get(),
        );
        batched_plan = Some(report.plan);
    }
    batched_us.sort_unstable();

    assert_eq!(baseline_plan, batched_plan);
    assert_eq!(batched_calls, (1, 1, 0, 0));
    let expected_sqlite_chunks = 2 * n.div_ceil(500);
    eprintln!(
        "sync planning 2k inbox: baseline_queries={baseline_single_queries} median={}us | \
         batched_sqlite_queries={expected_sqlite_chunks} median={}us",
        baseline_us[iters / 2],
        batched_us[iters / 2],
    );
}
