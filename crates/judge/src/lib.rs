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
use stagecoach_types::{Correction, Judge, JudgeError, Message, VerdictBody};

fn parallel_judgments(
    judge: &(impl Judge + Sync),
    items: &[(&Message, &[Correction])],
) -> Vec<Result<(VerdictBody, Option<f32>), JudgeError>> {
    std::thread::scope(|scope| {
        let workers: Vec<_> = items
            .chunks(items.len().div_ceil(8).max(1))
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
