use crate::mail_server::Imap;
use stagecoach_store::SqliteStore;
use stagecoach_types::*;
use std::cell::Cell;

fn mailbox(n: usize) -> Imap {
    let server = Imap::new();
    for i in 0..n {
        server.add(i as u32 + 1, INBOX, &format!("mail-{i}"))
    }
    server
}
struct JudgeFake(Cell<usize>);
impl Judge for JudgeFake {
    fn judge(&self, _: &Message, _: &[Correction]) -> Result<VerdictBody, JudgeError> {
        self.0.set(self.0.get() + 1);
        Ok(VerdictBody::Judged {
            kind: Kind::Reference,
            folder: None,
            content_class: "merchant_promotion".into(),
            next_step: "Review offer".into(),
            deadline: None,
            events: vec![],
            attachment_unread: false,
            suggest_delete: false,
        })
    }
    fn model(&self) -> String {
        "fake".into()
    }
    fn policy_hash(&self) -> String {
        "fake".into()
    }
}
/// A scorer with one fixed answer that counts its calls.
struct FixedScorer(Cell<usize>, f32);
impl Scorer for FixedScorer {
    fn score(&self, _: &Message) -> Score {
        self.0.set(self.0.get() + 1);
        Score::Ok(self.1)
    }
}
struct Silent;
impl Notify for Silent {
    fn notify(&self, _: &str, _: &str) {
        panic!("dry run notification")
    }
}

#[test]
fn thousand_mail_run_has_only_census_and_k_reads_and_reviewable_output() {
    for (n, k, census_count) in [(100, 0, 1), (100, 12, 1), (1015, 12, 1)] {
        let runner = mailbox(n);
        let mail = runner.backend();
        let store = SqliteStore::in_memory().unwrap();
        let judge = JudgeFake(Cell::new(0));
        let score = FixedScorer(Cell::new(0), 0.1);
        let cfg = stagecoach_sync::run::Config {
            batch_cap: k,
            ..Default::default()
        };
        let report = stagecoach_sync::run_sync(
            stagecoach_sync::Services {
                mail: &mail,
                store: &store,
                judge: &judge,
                scorer: &score,
                notify: &Silent,
            },
            &cfg,
            true,
            &[],
        );
        assert_eq!(report.exit_code(), 0, "{:?}", report.errors);
        assert_eq!((report.seen, report.judged), (n, k));
        assert_eq!(judge.0.get(), k);
        assert_eq!(score.0.get(), k);
        assert_eq!(report.timings.read.count, k);
        assert_eq!(report.timings.judge.count, k);
        assert_eq!(report.timings.score.count, k);
        assert_eq!(report.timings.reconcile.count, 1);
        let calls = runner.state().calls.clone();
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("UID SEARCH")).count(),
            census_count
        );
        assert_eq!(
            calls.iter().filter(|c| c.contains("BODY.PEEK[]")).count(),
            usize::from(k > 0)
        );
        let output = stagecoach_cli::output::sync_verbose(&report, false);
        assert_eq!(output["plan"].as_array().unwrap().len(), k);
        assert_eq!(
            stagecoach_cli::output::sync_verbose(&report, true)["plan"]
                .as_array()
                .unwrap()
                .len(),
            n
        );
        for row in output["plan"].as_array().unwrap() {
            assert!(row["sender"].is_string());
            assert!(row["subject"].is_string());
            assert_eq!(row["verdict"]["content_class"], "merchant_promotion");
            assert_eq!(row["score"]["state"], "ok");
        }
        assert!(stagecoach_cli::output::human("sync", &output).contains("Total:"));
        assert_eq!(store.get_setting("last_run").unwrap(), None);
    }
}

/// A thousand cached mails cost only timing totals and counts: a scored cache plans just the
/// batch with aggregated reasons and bounded output (verbose keeps every line and the new-mail
/// samples), and an unscored cache with a zero batch does no body read, judgment or score at
/// all, run after run.
#[test]
fn cached_mail_costs_only_timings_and_counts_without_reads_or_scores() {
    for (name, score, new_mails, runs) in [
        ("scored cache, empty batch", Some(0.9), 0, 1),
        ("scored cache, one new mail", Some(0.9), 1, 1),
        ("unscored cache, empty batch", None, 0, 2),
    ] {
        let runner = mailbox(1000);
        let mail = runner.backend();
        let store = SqliteStore::in_memory().unwrap();
        let judge = JudgeFake(Cell::new(0));
        for envelope in mail.list(INBOX, usize::MAX).unwrap() {
            store
                .put_verdict(&Verdict {
                    score,
                    key: envelope.key,
                    body: VerdictBody::Judged {
                        kind: Kind::Reference,
                        folder: None,
                        content_class: "merchant_promotion".into(),
                        next_step: String::new(),
                        deadline: None,
                        events: vec![],
                        attachment_unread: false,
                        suggest_delete: false,
                    },
                    model: judge.model(),
                    policy: judge.policy_hash(),
                    at: 0,
                })
                .unwrap();
        }
        // The batch runs against the same mailbox plus the new mails, counted from scratch.
        let current_runner = mailbox(1000 + new_mails);
        let current_mail = current_runner.backend();
        let cfg = stagecoach_sync::run::Config {
            batch_cap: new_mails,
            ..Default::default()
        };
        let scorer = FixedScorer(Cell::new(0), 0.9);
        for _ in 0..runs {
            let report = stagecoach_sync::run_sync(
                stagecoach_sync::Services {
                    mail: &current_mail,
                    store: &store,
                    judge: &judge,
                    scorer: &scorer,
                    notify: &Silent,
                },
                &cfg,
                true,
                &[],
            );
            assert_eq!(report.exit_code(), 0, "{name}: {:?}", report.errors);
            assert_eq!(
                (
                    report.judged,
                    report.timings.read.count,
                    report.timings.score.count,
                    scorer.0.get()
                ),
                (new_mails, new_mails, new_mails, new_mails),
                "{name}"
            );
            assert_eq!(
                current_runner
                    .state()
                    .calls
                    .iter()
                    .filter(|c| c.contains("BODY.PEEK[]"))
                    .count(),
                new_mails,
                "{name}"
            );
            if score.is_none() {
                assert!(
                    report.plan.iter().all(|p| p.decision
                        == Decision::Stay {
                            reason: StayReason::Unsure
                        }),
                    "{name}"
                );
                continue;
            }
            let output = stagecoach_cli::output::sync_verbose(&report, false);
            let verbose = stagecoach_cli::output::sync_verbose(&report, true);
            for phase in ["read", "score"] {
                assert_eq!(output["timings"][phase]["count"], new_mails, "{name}");
                assert_eq!(
                    output["timings"][phase]["total_ms"], verbose["timings"][phase]["total_ms"],
                    "{name}"
                );
                assert!(output["timings"][phase].get("calls").is_none());
                assert!(verbose["timings"][phase].get("calls").is_none());
            }
            assert_eq!(output["unchanged"].as_object().unwrap().len(), 1, "{name}");
            let (reason, count) = output["unchanged"]
                .as_object()
                .unwrap()
                .iter()
                .next()
                .unwrap();
            assert!(reason.contains("maybe_todo"), "{reason}");
            assert_eq!(*count, 1000);
            assert_eq!(
                output["plan"].as_array().unwrap().len(),
                new_mails,
                "{name}"
            );
            let text = stagecoach_cli::output::human("sync", &output);
            assert!(
                text.lines().count() < 25,
                "{name}: {} lines",
                text.lines().count()
            );
            assert!(!text.contains("mail-0@example.test"));
            let verbose_text = stagecoach_cli::output::human("sync", &verbose);
            assert!(verbose_text.contains("mail-0@example.test"));
            assert!(verbose_text.lines().count() > 2000);
            if new_mails == 1 {
                assert!(text.contains("mail-1000@example.test"));
            }
        }
        if score.is_none() {
            assert_eq!(judge.0.get(), 0, "{name}");
            assert!(current_runner
                .state()
                .calls
                .iter()
                .all(|c| !c.contains("BODY.PEEK[]")));
        }
    }
}
