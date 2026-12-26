//! Blocking mail classification. No mailbox writes or tool calls.
mod deadline;
mod decider;
pub use decider::{CascadeJudge, DeciderConfig, DeciderScores, SystemOneDecider};
pub mod eval;
mod http;
mod llm;
mod prompt;
mod scorer;

pub use llm::{JudgeConfig, LlmJudge};
pub use scorer::{JevConfig, JevScorer, QUESTION};
use stagecoach_types::{Correction, Judge, JudgeError, Message, Score, Scorer, VerdictBody};

fn parallel_judgments(
    judge: &(impl Judge + Sync),
    items: &[(&Message, &[Correction])],
) -> Vec<Result<(VerdictBody, Option<f32>), JudgeError>> {
    parallel_judgments_with(judge, items, 8)
}

fn parallel_scores_with(
    scorer: &(impl Scorer + Sync),
    items: &[&Message],
    max_workers: usize,
) -> Vec<Score> {
    if items.is_empty() {
        return Vec::new();
    }
    let workers = max_workers.max(1);
    std::thread::scope(|scope| {
        let workers: Vec<_> = items
            .chunks(items.len().div_ceil(workers).max(1))
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|mail| scorer.score(mail))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("scorer worker panicked"))
            .collect()
    })
}

fn parallel_judgments_with(
    judge: &(impl Judge + Sync),
    items: &[(&Message, &[Correction])],
    max_workers: usize,
) -> Vec<Result<(VerdictBody, Option<f32>), JudgeError>> {
    let workers = max_workers.max(1);
    std::thread::scope(|scope| {
        let workers: Vec<_> = items
            .chunks(items.len().div_ceil(workers).max(1))
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|(mail, examples)| judge.judge_with_score(mail, examples))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("judge worker panicked"))
            .collect()
    })
}
pub const DEFAULT_POLICY: &str = include_str!("../../../skill/policy.md");
pub const CLASSES: &[&str] = &[
    "merchant_promotion",
    "newsletter",
    "voucher",
    "entitlement",
    "receipt",
    "notification",
    "general",
];
