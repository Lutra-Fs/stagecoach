use serde_json::{json, Value};
use stagecoach_himalaya::{CommandOutput, CommandRunner, Config, Himalaya};
use stagecoach_store::SqliteStore;
use stagecoach_types::*;
use std::{
    cell::{Cell, RefCell},
    path::Path,
    time::{Duration, Instant},
};

struct Runner {
    n: usize,
    calls: RefCell<Vec<(String, Duration)>>,
}
impl CommandRunner for &Runner {
    fn run(&self, _: &Path, args: &[String], _: Duration) -> Result<CommandOutput, BackendError> {
        let start = Instant::now();
        let (kind, value) = if args.iter().any(|a| a == "envelope") {
            let size: usize = args[args.iter().position(|a| a == "--page-size").unwrap() + 1]
                .parse()
                .unwrap();
            let template: Value =
                serde_json::from_str(include_str!("../../himalaya/tests/fixtures/envelopes.json"))
                    .unwrap();
            let rows: Vec<_> = (0..self.n.min(size))
                .map(|i| {
                    let mut row = template["envelopes"][0].clone();
                    row["id"] = json!(i.to_string());
                    row["messageId"] = json!(format!("mail-{i}@example.test"));
                    rowsafe(row)
                })
                .collect();
            (
                "census",
                json!({"envelopes": rows, "errors": [], "nextPage": if self.n > size { Some("2") } else { None }, "total": self.n}),
            )
        } else {
            assert!(args.iter().any(|a| a == "read"));
            (
                "read",
                serde_json::from_str(include_str!("../../himalaya/tests/fixtures/message.json"))
                    .unwrap(),
            )
        };
        let stdout = serde_json::to_vec(&value).unwrap();
        self.calls.borrow_mut().push((kind.into(), start.elapsed()));
        Ok(CommandOutput {
            exit_code: Some(0),
            stdout,
            stderr: vec![],
        })
    }
}
fn rowsafe(mut row: Value) -> Value {
    row["flags"] = json!([{"raw": "\\Seen", "iana": "seen"}]);
    row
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
struct ScoreFake(Cell<usize>);
impl Scorer for ScoreFake {
    fn score(&self, _: &Message) -> Score {
        self.0.set(self.0.get() + 1);
        Score::Ok(0.1)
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
        let runner = Runner {
            n,
            calls: RefCell::new(vec![]),
        };
        let mail = Himalaya::with_runner(Config::default(), &runner);
        let store = SqliteStore::in_memory().unwrap();
        let judge = JudgeFake(Cell::new(0));
        let score = ScoreFake(Cell::new(0));
        let cfg = stagecoach_sync::run::Config {
            batch_cap: k,
            ..Default::default()
        };
        let report = stagecoach_cli::run_sync(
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
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), census_count + k);
        assert_eq!(calls.iter().filter(|(kind, _)| kind == "read").count(), k);
        eprintln!(
            "N={n} K={k}: {} commands, {:?}",
            calls.len(),
            calls.iter().map(|(_, t)| *t).sum::<Duration>()
        );
        let output = stagecoach_cli::output::sync(&report);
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

struct HighScorer(Cell<usize>);
impl Scorer for HighScorer {
    fn score(&self, _: &Message) -> Score {
        self.0.set(self.0.get() + 1);
        Score::Ok(0.9)
    }
}

#[test]
fn cached_scored_mail_has_only_timing_totals_and_counts() {
    let runner = Runner {
        n: 1000,
        calls: RefCell::new(vec![]),
    };
    let mail = Himalaya::with_runner(Config::default(), &runner);
    let store = SqliteStore::in_memory().unwrap();
    let judge = JudgeFake(Cell::new(0));
    for envelope in mail.list(INBOX, usize::MAX).unwrap() {
        store
            .put_verdict(&Verdict {
                score: Some(0.9),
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
    // Also exercise mixed cached/new output, preserving new-mail samples.
    for k in [0, 1] {
        let current_runner = Runner {
            n: 1000 + k,
            calls: RefCell::new(vec![]),
        };
        let current_mail = Himalaya::with_runner(Config::default(), &current_runner);
        let cfg = stagecoach_sync::run::Config {
            batch_cap: k,
            ..Default::default()
        };
        let scorer = HighScorer(Cell::new(0));
        let report = stagecoach_cli::run_sync(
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
        assert_eq!(report.exit_code(), 0, "{:?}", report.errors);
        assert_eq!(report.judged, k);
        assert_eq!(scorer.0.get(), k);
        assert_eq!(
            current_runner
                .calls
                .borrow()
                .iter()
                .filter(|(kind, _)| kind == "read")
                .count(),
            k
        );
        assert_eq!(report.timings.read.count, k);
        assert_eq!(report.timings.score.count, k);
        let output = stagecoach_cli::output::sync(&report);
        let verbose = stagecoach_cli::output::sync_verbose(&report, true);
        for phase in ["read", "score"] {
            assert_eq!(output["timings"][phase]["count"], k);
            assert_eq!(
                output["timings"][phase]["total_ms"],
                verbose["timings"][phase]["total_ms"]
            );
            assert!(output["timings"][phase].get("calls").is_none());
            assert!(verbose["timings"][phase].get("calls").is_none());
        }
        assert_eq!(output["unchanged"].as_object().unwrap().len(), 1);
        let (reason, count) = output["unchanged"]
            .as_object()
            .unwrap()
            .iter()
            .next()
            .unwrap();
        assert!(reason.contains("maybe_todo"), "{reason}");
        assert_eq!(count, 1000);
        assert_eq!(output["plan"].as_array().unwrap().len(), k);
        let text = stagecoach_cli::output::human("sync", &output);
        assert!(text.lines().count() < 25, "{} lines", text.lines().count());
        assert!(!text.contains("mail-0@example.test"));
        let verbose_text = stagecoach_cli::output::human("sync", &verbose);
        assert!(verbose_text.contains("mail-0@example.test"));
        assert!(verbose_text.lines().count() > 2000);
        if k == 1 {
            assert!(text.contains("mail-1000@example.test"));
        }
    }
}

#[test]
fn thousand_cached_missing_scores_with_zero_batch_do_no_body_reads_or_scores() {
    let runner = Runner {
        n: 1000,
        calls: RefCell::new(vec![]),
    };
    let mail = Himalaya::with_runner(Config::default(), &runner);
    let store = SqliteStore::in_memory().unwrap();
    let judge = JudgeFake(Cell::new(0));
    for envelope in mail.list(INBOX, usize::MAX).unwrap() {
        store
            .put_verdict(&Verdict {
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
                score: None,
                model: judge.model(),
                policy: judge.policy_hash(),
                at: 0,
            })
            .unwrap();
    }
    runner.calls.borrow_mut().clear();
    let scorer = HighScorer(Cell::new(0));
    let cfg = stagecoach_sync::run::Config {
        batch_cap: 0,
        ..Default::default()
    };
    for _ in 0..2 {
        let report = stagecoach_cli::run_sync(
            stagecoach_sync::Services {
                mail: &mail,
                store: &store,
                judge: &judge,
                scorer: &scorer,
                notify: &Silent,
            },
            &cfg,
            true,
            &[],
        );
        assert_eq!(report.exit_code(), 0);
        assert_eq!(
            (
                report.judged,
                report.planned_moves,
                report.timings.read.count,
                report.timings.score.count
            ),
            (0, 0, 0, 0)
        );
        assert!(report.plan.iter().all(|p| p.decision
            == Decision::Stay {
                reason: StayReason::Unsure
            }));
    }
    assert_eq!(scorer.0.get(), 0);
    assert_eq!(judge.0.get(), 0);
    assert!(runner
        .calls
        .borrow()
        .iter()
        .all(|(kind, _)| kind == "census"));
}
