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
